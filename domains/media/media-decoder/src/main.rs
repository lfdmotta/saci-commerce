//! O worker da imagem de personalização como binário próprio (testes e
//! montagens que preferem um executável separado). Ver [`saci_media_decoder::worker`].

fn main() {
    std::process::exit(saci_media_decoder::worker::worker_main());
}
