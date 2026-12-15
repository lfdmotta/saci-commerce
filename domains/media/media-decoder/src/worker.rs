//! O worker isolado (tarefa 12, S-12) e quem o chama.
//!
//! ```text
//! esteira ──(bytes pela entrada padrão)──▶ worker ──(versões pela saída padrão)──▶ esteira
//!            sem variável de ambiente          só lê a entrada e escreve a saída
//!            teto de tempo (mata o processo)   teto de memória (e, no Linux, de CPU,
//!                                              arquivos e chamadas de sistema)
//! ```
//!
//! Qualquer falha do worker (teto estourado, processo morto, saída quebrada)
//! vira a recusa `unreadable`: a esteira nunca responde 500 por causa de uma
//! imagem.
//!
//! **Formato da saída.** `SMD1`, um byte de situação e, depois, blocos com
//! tamanho na frente (`u32`, big-endian):
//!
//! | Situação | Blocos |
//! | --- | --- |
//! | `0` (pronta) | JSON das medidas e do QR Code; produção; prévia; modelo |
//! | `1` (recusada) | JSON do motivo |

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::measures::{Measures, measure};
use crate::qr::{QrOutcome, scan};
use crate::render::{Png, Versions, decode, versions};
use crate::sniff::precheck;
use crate::{Limits, Rejection, WORKER_FLAG};

/// Maior entrada lida (o envio tem até 15 MB).
pub const MAX_INPUT: u64 = 15 * 1024 * 1024;
/// Maior saída aceita do worker.
pub const MAX_OUTPUT: u64 = 96 * 1024 * 1024;
const MAGIC: &[u8; 4] = b"SMD1";

/// O que a esteira guarda de uma imagem aceita.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    /// As três versões.
    pub versions: Versions,
    /// As medidas da versão do modelo.
    pub measures: Measures,
    /// O QR Code (só `none` ou `pass`; o resto já foi recusado).
    pub qr_code: QrOutcome,
}

/// A cadeia inteira, no processo atual: conferência sem decodificar,
/// decodificação, versões, medidas e QR Code. O worker roda isto depois de se
/// fechar; a esteira nunca o chama direto, só por [`run`].
///
/// # Errors
///
/// O motivo da recusa.
pub fn process(bytes: &[u8], content_type: &str, limits: &Limits) -> Result<Output, Rejection> {
    let (kind, _, _) = precheck(bytes, content_type, limits)?;
    let image = decode(bytes, kind, limits)?;
    let (versions, model) = versions(&image)?;
    drop(image);
    let qr_code = if limits.check_qr {
        scan(&model)?
    } else {
        QrOutcome::None
    };
    Ok(Output {
        measures: measure(&model),
        versions,
        qr_code,
    })
}

#[derive(Debug, Serialize, Deserialize)]
struct Head {
    measures: Measures,
    qr_code: String,
    dims: [[u32; 2]; 3],
}

#[derive(Debug, Serialize, Deserialize)]
struct Refusal {
    reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    contact_kind: Option<String>,
}

fn block(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// A saída do worker, pronta para a saída padrão.
#[must_use]
pub fn encode_frame(result: &Result<Output, Rejection>) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    match result {
        Ok(o) => {
            out.push(0);
            let v = &o.versions;
            let head = Head {
                measures: o.measures.clone(),
                qr_code: o.qr_code.as_str().to_owned(),
                dims: [&v.production, &v.preview, &v.model].map(|p| [p.width, p.height]),
            };
            block(&mut out, &serde_json::to_vec(&head).unwrap_or_default());
            for png in [&v.production, &v.preview, &v.model] {
                block(&mut out, &png.bytes);
            }
        }
        Err(r) => {
            out.push(1);
            let refusal = Refusal {
                reason: r.reason().to_owned(),
                contact_kind: r.contact_kind().map(|k| k.as_str().to_owned()),
            };
            block(&mut out, &serde_json::to_vec(&refusal).unwrap_or_default());
        }
    }
    out
}

/// Lê um bloco e avança.
fn take<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = usize::try_from(u32::from_be_bytes(input.get(..4)?.try_into().ok()?)).ok()?;
    let bytes = input.get(4..4 + len)?;
    *input = &input[4 + len..];
    Some(bytes)
}

/// Lê a saída do worker. Qualquer coisa fora do formato é `unreadable`.
///
/// # Errors
///
/// O motivo da recusa (do worker, ou `unreadable`).
pub fn decode_frame(frame: &[u8]) -> Result<Output, Rejection> {
    let parse = || -> Option<Result<Output, Rejection>> {
        let mut rest = frame.strip_prefix(MAGIC)?;
        let (&status, tail) = rest.split_first()?;
        rest = tail;
        if status == 1 {
            let refusal: Refusal = serde_json::from_slice(take(&mut rest)?).ok()?;
            return Some(Err(Rejection::parse(
                &refusal.reason,
                refusal.contact_kind.as_deref(),
            )?));
        }
        if status != 0 {
            return None;
        }
        let head: Head = serde_json::from_slice(take(&mut rest)?).ok()?;
        let qr_code = match head.qr_code.as_str() {
            "none" => QrOutcome::None,
            "pass" => QrOutcome::Pass,
            _ => return None,
        };
        let mut pngs = Vec::with_capacity(3);
        for [width, height] in head.dims {
            let bytes = take(&mut rest)?.to_vec();
            if !bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
                return None;
            }
            pngs.push(Png {
                width,
                height,
                bytes,
            });
        }
        if !rest.is_empty() {
            return None;
        }
        let model = pngs.pop()?;
        let preview = pngs.pop()?;
        let production = pngs.pop()?;
        Some(Ok(Output {
            versions: Versions {
                production,
                preview,
                model,
            },
            measures: head.measures,
            qr_code,
        }))
    };
    parse().unwrap_or(Err(Rejection::Unreadable))
}

/// Como chamar o worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerCommand {
    /// Um programa e os argumentos que o põem em modo worker.
    Process {
        /// O executável.
        program: PathBuf,
        /// Os argumentos antes dos tetos (ex.: [`WORKER_FLAG`]).
        args: Vec<String>,
    },
    /// Na mesma thread, sem isolamento: só para os testes da esteira.
    #[cfg(feature = "in-process")]
    InProcess,
}

impl WorkerCommand {
    /// O próprio executável, em modo worker: o binário da função (nuvem) ou o
    /// servidor de desenvolvimento chamam [`dispatch`] no começo do `main`.
    ///
    /// # Errors
    ///
    /// Quando o sistema não diz o caminho do executável.
    pub fn current_exe() -> std::io::Result<Self> {
        Ok(Self::Process {
            program: std::env::current_exe()?,
            args: vec![WORKER_FLAG.to_owned()],
        })
    }
}

/// Os argumentos dos tetos.
fn limit_args(content_type: &str, limits: &Limits) -> Vec<String> {
    vec![
        "--content-type".into(),
        content_type.into(),
        "--max-pixels".into(),
        limits.max_pixels.to_string(),
        "--min-side".into(),
        limits.min_side.to_string(),
        "--memory".into(),
        limits.memory_bytes.to_string(),
        "--timeout-ms".into(),
        limits.timeout.as_millis().to_string(),
        "--check-qr".into(),
        limits.check_qr.to_string(),
    ]
}

/// Lê os tetos dos argumentos do worker.
fn parse_args(args: &[String]) -> Option<(String, Limits)> {
    let value = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    Some((
        value("--content-type")?,
        Limits {
            max_pixels: value("--max-pixels")?.parse().ok()?,
            min_side: value("--min-side")?.parse().ok()?,
            memory_bytes: value("--memory")?.parse().ok()?,
            timeout: Duration::from_millis(value("--timeout-ms")?.parse().ok()?),
            check_qr: value("--check-qr")?.parse().ok()?,
        },
    ))
}

/// Roda o worker com a imagem e espera, até o teto de tempo. Qualquer falha
/// (não abriu, morreu, estourou o tempo, saída quebrada) é `unreadable`.
///
/// # Errors
///
/// O motivo da recusa.
pub fn run(
    command: &WorkerCommand,
    bytes: &[u8],
    content_type: &str,
    limits: &Limits,
) -> Result<Output, Rejection> {
    let (program, args) = match command {
        WorkerCommand::Process { program, args } => (program, args),
        #[cfg(feature = "in-process")]
        WorkerCommand::InProcess => return process(bytes, content_type, limits),
    };
    let mut child = Command::new(program)
        .args(args)
        .args(limit_args(content_type, limits))
        // Sem herança de ambiente: o worker nunca vê credencial.
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Rejection::Unreadable)?;
    let deadline = Instant::now() + limits.timeout;
    let mut stdin = child.stdin.take().ok_or(Rejection::Unreadable)?;
    let input = bytes.to_vec();
    let writer = thread::spawn(move || {
        // Erro aqui é o worker que fechou antes: o resultado diz o porquê.
        let _ = stdin.write_all(&input);
    });
    let stdout = child.stdout.take().ok_or(Rejection::Unreadable)?;
    let reader = thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.take(MAX_OUTPUT).read_to_end(&mut out);
        out
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let _ = writer.join();
    let frame = reader.join().unwrap_or_default();
    match status {
        Some(s) if s.success() => decode_frame(&frame),
        _ => Err(Rejection::Unreadable),
    }
}

/// O começo do `main` de um binário que pode virar worker: com
/// [`WORKER_FLAG`] no primeiro argumento, roda o worker e sai com o código
/// dele; sem, não faz nada.
pub fn dispatch() {
    if std::env::args().nth(1).as_deref() == Some(WORKER_FLAG) {
        std::process::exit(worker_main());
    }
}

/// O worker: fecha o processo, lê a imagem da entrada padrão, roda
/// [`process`] e escreve a saída. Devolve o código de saída.
#[must_use]
pub fn worker_main() -> i32 {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--probe") {
        return probe();
    }
    let Some((content_type, limits)) = parse_args(&args) else {
        return 2;
    };
    if harden(&limits).is_err() {
        return 3;
    }
    let mut input = Vec::new();
    if std::io::stdin()
        .lock()
        .take(MAX_INPUT + 1)
        .read_to_end(&mut input)
        .is_err()
    {
        return 4;
    }
    let result = if input.len() as u64 > MAX_INPUT {
        Err(Rejection::Unreadable)
    } else {
        process(&input, &content_type, &limits)
    };
    let frame = encode_frame(&result);
    let mut out = std::io::stdout().lock();
    if out.write_all(&frame).and_then(|()| out.flush()).is_err() {
        return 5;
    }
    0
}

/// Diz, em JSON, o que o worker consegue fazer depois de se fechar: abrir
/// conexão, abrir arquivo, quantas variáveis de ambiente vê. Usado pelo teste
/// de isolamento.
fn probe() -> i32 {
    let limits = Limits::default();
    let hardened = harden(&limits).is_ok();
    let network = std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], 9)),
        Duration::from_millis(200),
    );
    // Recusado pela porta fechada ainda é "conseguiu tentar"; só o bloqueio do
    // sistema conta como sem rede.
    let network_allowed =
        !matches!(&network, Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied);
    let file = std::fs::File::open(std::env::args().next().unwrap_or_default()).is_ok();
    let report = serde_json::json!({
        "hardened": hardened,
        "network_allowed": network_allowed,
        "file_open": file,
        "env_vars": std::env::vars_os().count(),
    });
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{report}").is_err() {
        return 5;
    }
    0
}

/// Fecha o processo antes de tocar na imagem. No Linux: tetos de memória, de
/// CPU, de arquivos abertos (só a entrada, a saída e o erro) e de tamanho de
/// arquivo gravado (zero), e as chamadas de rede e de criação de processo
/// bloqueadas por seccomp. Fora do Linux, só os tetos da decodificação e o de
/// tempo de quem chama (P-19).
#[cfg(target_os = "linux")]
fn harden(limits: &Limits) -> Result<(), String> {
    use std::collections::BTreeMap;

    use rlimit::{Resource, setrlimit};
    use seccompiler::{BpfProgram, SeccompAction, SeccompFilter, SeccompRule, TargetArch};

    // O espaço de endereços inclui o binário e as bibliotecas: folga de 256 MB.
    let memory = limits.memory_bytes.saturating_add(256 * 1024 * 1024);
    let cpu = limits.timeout.as_secs().saturating_add(1);
    setrlimit(Resource::AS, memory, memory).map_err(|e| e.to_string())?;
    setrlimit(Resource::CPU, cpu, cpu).map_err(|e| e.to_string())?;
    setrlimit(Resource::FSIZE, 0, 0).map_err(|e| e.to_string())?;
    setrlimit(Resource::NOFILE, 3, 3).map_err(|e| e.to_string())?;
    setrlimit(Resource::NPROC, 0, 0).map_err(|e| e.to_string())?;

    let mut denied = vec![
        libc::SYS_socket,
        libc::SYS_socketpair,
        libc::SYS_connect,
        libc::SYS_bind,
        libc::SYS_listen,
        libc::SYS_accept4,
        libc::SYS_sendto,
        libc::SYS_sendmsg,
        libc::SYS_execve,
        libc::SYS_execveat,
        libc::SYS_ptrace,
    ];
    #[cfg(target_arch = "x86_64")]
    denied.extend([libc::SYS_accept, libc::SYS_fork, libc::SYS_vfork]);
    let rules: BTreeMap<i64, Vec<SeccompRule>> =
        denied.into_iter().map(|s| (s, Vec::new())).collect();
    let arch = TargetArch::try_from(std::env::consts::ARCH).map_err(|e| e.to_string())?;
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(u32::try_from(libc::EACCES).unwrap_or(13)),
        arch,
    )
    .map_err(|e| e.to_string())?;
    let program: BpfProgram = filter
        .try_into()
        .map_err(|e: seccompiler::BackendError| e.to_string())?;
    seccompiler::apply_filter_all_threads(&program).map_err(|e| e.to_string())
}

#[cfg(not(target_os = "linux"))]
#[allow(clippy::unnecessary_wraps)]
fn harden(_limits: &Limits) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use image::{Rgba, RgbaImage};

    use super::*;
    use crate::render::encode;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let image = RgbaImage::from_fn(w, h, |x, _| {
            if x % 10 == 0 {
                Rgba([0, 0, 0, 255])
            } else {
                Rgba([0, 0, 0, 0])
            }
        });
        encode(&image).map(|p| p.bytes).unwrap_or_default()
    }

    #[test]
    fn cadeia_no_processo() -> Result<(), String> {
        let out = process(&png(1_200, 700), "image/png", &Limits::default())
            .map_err(Rejection::reason)?;
        assert_eq!(
            (
                out.versions.production.width,
                out.versions.production.height
            ),
            (1_200, 700)
        );
        assert_eq!(out.versions.preview.width, 800);
        assert_eq!(out.qr_code, QrOutcome::None);
        assert_eq!(out.measures.border_color, "mixed");
        Ok(())
    }

    /// Tarefa 72: bomba de descompressão dentro dos tetos. Um PNG de
    /// 4.000 × 4.000 px todo transparente tem poucos KB e vira 64 MB de pixels:
    /// passa (cabe nos tetos), sem erro e com as versões no tamanho certo. O
    /// que passa dos tetos é recusado pelo cabeçalho, antes de decodificar
    /// (`sniff::tests::bomba_de_60000_px_recusada_sem_decodificar`).
    #[test]
    fn bomba_de_descompressao_dentro_dos_tetos() -> Result<(), String> {
        let blank = image::RgbaImage::new(4_000, 4_000);
        let bytes = encode(&blank).map_err(Rejection::reason)?.bytes;
        assert!(bytes.len() < 512 * 1024, "{} bytes", bytes.len());
        let out = process(&bytes, "image/png", &Limits::default()).map_err(Rejection::reason)?;
        assert!(out.versions.production.width <= crate::render::PRODUCTION);
        assert_eq!(out.versions.preview.width, crate::render::PREVIEW);
        assert!(out.versions.model.bytes.len() <= crate::render::MODEL_MAX_BYTES);
        Ok(())
    }

    /// O mesmo PNG com teto de pixels menor é recusado antes de decodificar.
    #[test]
    fn bomba_acima_do_teto_recusada() {
        let blank = image::RgbaImage::new(4_000, 4_000);
        let Ok(png) = encode(&blank) else {
            return;
        };
        let limits = Limits {
            max_pixels: 1_000_000,
            ..Limits::default()
        };
        assert!(process(&png.bytes, "image/png", &limits).is_err());
    }

    #[test]
    fn quadro_vai_e_volta() {
        let ok = process(&png(800, 600), "image/png", &Limits::default());
        assert!(ok.is_ok());
        assert_eq!(decode_frame(&encode_frame(&ok)), ok);
        for r in [
            Rejection::TooSmall,
            Rejection::QrContact(crate::ContactKind::Email),
        ] {
            assert_eq!(decode_frame(&encode_frame(&Err(r))), Err(r));
        }
    }

    #[test]
    fn quadro_quebrado_e_unreadable() {
        let good = encode_frame(&process(&png(800, 600), "image/png", &Limits::default()));
        for bad in [
            Vec::new(),
            b"SMD2".to_vec(),
            good[..good.len() - 1].to_vec(),
            [good.as_slice(), b"x"].concat(),
            [b"SMD1".as_slice(), &[7]].concat(),
            [b"SMD1".as_slice(), &[1, 0, 0, 0, 2], b"{}"].concat(),
        ] {
            assert_eq!(decode_frame(&bad), Err(Rejection::Unreadable));
        }
    }

    #[test]
    fn argumentos_dos_tetos_vao_e_voltam() {
        let l = Limits {
            max_pixels: 5,
            min_side: 6,
            memory_bytes: 7,
            timeout: Duration::from_millis(8),
            check_qr: false,
        };
        let args = limit_args("image/png", &l);
        assert_eq!(parse_args(&args), Some(("image/png".into(), l)));
        assert_eq!(parse_args(&args[..4]), None);
    }

    #[test]
    fn programa_que_nao_existe_e_unreadable() {
        let cmd = WorkerCommand::Process {
            program: PathBuf::from("saci-programa-que-nao-existe"),
            args: Vec::new(),
        };
        assert_eq!(
            run(&cmd, &png(800, 600), "image/png", &Limits::default()),
            Err(Rejection::Unreadable)
        );
    }
}
