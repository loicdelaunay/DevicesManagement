//! Compile `proto/relais.proto` sans dépendre d'un binaire `protoc` installé :
//! `protox` (compilateur Protobuf en Rust pur) produit le descripteur,
//! `prost-build` génère le code Rust.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=proto/relais.proto");
    let descriptors = protox::compile(["proto/relais.proto"], ["proto"])?;
    prost_build::Config::new().compile_fds(descriptors)?;
    Ok(())
}
