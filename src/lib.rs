pub mod commands;
pub mod compat_ws;
pub mod config;
pub(crate) mod config_imports;
pub mod controller;
pub mod displays;
pub mod input;
pub mod ipc;
pub mod lab;
pub mod layout;
pub mod model;
pub mod recovery;
pub mod render;
pub mod rules;
pub mod runtime;
pub mod switcher;
pub mod timeline;
pub mod win32;

pub(crate) fn hex_bytes(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}
