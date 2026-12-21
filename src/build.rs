use std::fs;

use clap_complete::{generate_to, Shell};

include!("cli.rs");

fn main() {
    println!("cargo:rerun-if-env-changed=SHELL_COMPLETIONS_DIR");
    for file in ["src/cli.rs", "src/lab_cli.rs", "src/build.rs"] {
        println!("cargo:rerun-if-changed={file}");
    }
    let var = std::env::var_os("SHELL_COMPLETIONS_DIR").or_else(|| std::env::var_os("OUT_DIR"));
    let outdir = match var {
        None => return,
        Some(outdir) => outdir,
    };
    fs::create_dir_all(&outdir).unwrap();

    let mut command = build_command();
    for shell in [
        Shell::Bash,
        Shell::Fish,
        Shell::Zsh,
        Shell::PowerShell,
        Shell::Elvish,
    ] {
        generate_to(shell, &mut command, "superfine", &outdir).unwrap();
    }
}
