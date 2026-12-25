mod agents;
mod agy_mcp;
mod antigravity;
mod bridge;
mod bridge_host;
mod cli;
mod config;
mod dashboard;
#[cfg(unix)]
mod detach;
mod doctor;
mod file_lock;
mod launch;
mod local_net;
mod model_catalog;
mod model_picker;
mod network;
mod ollama;
mod openai_server;
mod profile_test;
mod remote;
mod runtime;
mod tui;
mod update;
mod usage;
mod wait;

use std::process::ExitCode;

fn main() -> ExitCode {
    match runtime::early_dispatch() {
        Ok(Some(code)) => return code,
        Ok(None) => {}
        Err(error) => {
            eprintln!("error: {error:#}");
            return ExitCode::FAILURE;
        }
    }
    match cli::run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            let message = format!("{error:#}");
            eprintln!("error: {message}");
            if let Some(note) = config::other_dir_note(&message) {
                eprintln!("note: {note}");
            }
            ExitCode::FAILURE
        }
    }
}
