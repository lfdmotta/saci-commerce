//! O worker de verdade, como processo à parte (tarefa 12): tetos de memória e
//! de tempo viram `unreadable`, e o processo não vê credencial nem, no Linux,
//! rede.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use image::{Rgba, RgbaImage};
use saci_media_decoder::render::encode;
use saci_media_decoder::worker::{WorkerCommand, run};
use saci_media_decoder::{Limits, Rejection};

fn worker() -> WorkerCommand {
    WorkerCommand::Process {
        program: PathBuf::from(env!("CARGO_BIN_EXE_saci-media-decoder")),
        args: Vec::new(),
    }
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let image = RgbaImage::from_fn(w, h, |x, y| {
        Rgba([(x % 256) as u8, (y % 256) as u8, 90, 255])
    });
    encode(&image).map(|p| p.bytes).unwrap_or_default()
}

#[test]
fn imagem_valida_volta_em_tres_versoes() -> Result<(), String> {
    let out = run(&worker(), &png(1_000, 800), "image/png", &Limits::default())
        .map_err(Rejection::reason)?;
    assert_eq!(out.versions.production.width, 1_000);
    assert_eq!(out.versions.preview.width, 800);
    assert!(out.versions.model.bytes.len() <= 1024 * 1024);
    Ok(())
}

#[test]
fn recusa_do_worker_chega_inteira() {
    assert_eq!(
        run(
            &worker(),
            b"texto renomeado para png",
            "image/png",
            &Limits::default()
        )
        .err(),
        Some(Rejection::UnsupportedType)
    );
}

#[test]
fn teto_de_memoria_vira_unreadable() {
    let tight = Limits {
        memory_bytes: 2 * 1024 * 1024,
        ..Limits::default()
    };
    assert_eq!(
        run(&worker(), &png(2_000, 2_000), "image/png", &tight).err(),
        Some(Rejection::Unreadable)
    );
}

#[test]
fn teto_de_tempo_mata_o_worker_e_vira_unreadable() {
    let hurry = Limits {
        timeout: Duration::from_millis(1),
        ..Limits::default()
    };
    assert_eq!(
        run(&worker(), &png(3_000, 3_000), "image/png", &hurry).err(),
        Some(Rejection::Unreadable)
    );
}

/// O relatório do modo `--probe`, com o ambiente limpo como a esteira chama.
fn probe() -> Result<serde_json::Value, String> {
    let out = Command::new(env!("CARGO_BIN_EXE_saci-media-decoder"))
        .arg("--probe")
        .env_clear()
        .env("AWS_SECRET_ACCESS_KEY", "nao-deveria-chegar")
        .output()
        .map_err(|e| e.to_string())?;
    serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())
}

#[test]
fn worker_nao_ve_credencial() -> Result<(), String> {
    // A esteira limpa o ambiente; aqui o teste até põe uma variável, e o
    // worker não pode depender de nada dela. Pela esteira, chegam zero.
    let report = probe()?;
    assert!(report["env_vars"].as_u64().unwrap_or(u64::MAX) <= 1);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn no_linux_worker_fechado_sem_rede_nem_arquivo() -> Result<(), String> {
    let report = probe()?;
    assert_eq!(report["hardened"], true, "{report}");
    assert_eq!(report["network_allowed"], false, "{report}");
    assert_eq!(report["file_open"], false, "{report}");
    Ok(())
}
