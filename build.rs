#![allow(dead_code, unused_imports)]
use std::fs::create_dir_all;

#[path = "src/cli.rs"]
mod cli;

fn main() {
    println!("cargo:rerun-if-changed=src/cli.rs");
    println!("cargo:rerun-if-changed=build.rs");

    let out_dir_env = std::env::var_os("RHLK_COMPLETIONS_DIR");
    let target_dirs = if let Some(ref path) = out_dir_env {
        vec![std::path::PathBuf::from(path)]
    } else {
        let mut dirs = Vec::new();
        if let Some(out) = std::env::var_os("OUT_DIR") {
            dirs.push(std::path::PathBuf::from(out));
        }
        let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").unwrap();
        let completions_dir = std::path::Path::new(&manifest_dir).join("completions");
        dirs.push(completions_dir);
        dirs
    };

    let mut cmd = <cli::Args as clap::CommandFactory>::command();
    for out_dir in target_dirs {
        create_dir_all(&out_dir).unwrap();
        for shell in &[
            clap_complete::Shell::Bash,
            clap_complete::Shell::Zsh,
            clap_complete::Shell::Fish,
            clap_complete::Shell::Elvish,
        ] {
            clap_complete::generate_to(*shell, &mut cmd, "rhlk", &out_dir).unwrap();
        }
    }
}
