//! nui-neon: terminal multiplexer driven by authoritative KDL state.

#[cfg(not(unix))]
compile_error!("nui-neon currently requires Unix (macOS or Linux)");

mod activity;
mod agent;
mod app;
mod cli;
mod client;
mod config;
mod decoration;
mod gestures;
mod git_status;
mod help;
mod input;
mod ipc;
mod kdl_codec;
mod keys;
mod lifecycle;
mod line_input;
mod nav_fs;
mod nav_list;
mod nav_tree;
mod nav_visits;
mod notification;
mod plugin;
mod runtime;
mod search;
mod server;
mod state;
mod store;
mod ui;
mod view_layout;
mod visual;

use std::{env, process::ExitCode};

pub fn shell() -> String {
    env::var("SHELL")
        .ok()
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "/bin/sh".into())
}

fn main() -> ExitCode {
    match cli::Options::parse(env::args().skip(1).collect()).and_then(cli::run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("nui-neon: {error}");
            ExitCode::FAILURE
        }
    }
}
