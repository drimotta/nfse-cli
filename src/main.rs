// SPDX-License-Identifier: GPL-3.0-only
mod cli;

fn main() {
    // RUST_LOG=nfse=info logs when the token signs the TLS handshake.
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("off")).init();
    let code = cli::main().unwrap_or_else(|e| {
        eprintln!("error: {e}");
        cli::exit_code(&e)
    });
    std::process::exit(code);
}
