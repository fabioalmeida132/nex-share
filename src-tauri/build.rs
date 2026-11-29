//! The VPS address is baked into the app at build time, from the TELASHARE_SERVER environment
//! variable or, if unset, from a git-ignored `.env` file at the project root.

use std::path::Path;

const VAR: &str = "TELASHARE_SERVER";

fn main() {
    let env_file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../.env");
    println!("cargo:rerun-if-env-changed={VAR}");
    println!("cargo:rerun-if-changed={}", env_file.display());

    let server = std::env::var(VAR)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| read_env_file(&env_file))
        .unwrap_or_else(|| {
            panic!("\n\nDefina {VAR} (ex.: wss://seu-dominio/ws) no ambiente ou no arquivo .env da raiz do projeto.\n\n")
        });
    let server = server.trim();
    let valid = (server.starts_with("wss://") || server.starts_with("ws://"))
        && !server.chars().any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | '<' | '>'));
    if !valid {
        panic!("\n\n{VAR} inválido: {server:?}. Use algo como wss://seu-dominio/ws\n\n");
    }
    println!("cargo:rustc-env={VAR}={server}");

    tauri_build::build()
}

fn read_env_file(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines().find_map(|line| {
        let (key, value) = line.trim().split_once('=')?;
        (key.trim() == VAR).then(|| value.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
    })
}
