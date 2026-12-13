//! Compile l'interface Slint. La bibliothèque Material 3 Components (MIT) est
//! embarquée dans `material-1.1.0/` et exposée sous le nom `@material`.

use std::collections::HashMap;
use std::path::Path;

fn main() {
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let material = Path::new(&manifest).join("material-1.1.0/material.slint");
    let config = slint_build::CompilerConfiguration::new()
        .with_library_paths(HashMap::from([("material".to_string(), material)]))
        .with_style("material".into());
    slint_build::compile_with_config("ui/app.slint", config)
        .expect("compilation de l'interface Slint");
}
