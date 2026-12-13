#![recursion_limit = "256"]

pub mod adaptive;
pub mod dash;
#[cfg(not(target_os = "android"))]
mod engine;
#[cfg(not(target_os = "android"))]
pub mod library;
pub mod pipeline;
#[cfg(not(target_os = "android"))]
pub mod platform;
pub mod sabr;
#[cfg(not(target_os = "android"))]
mod store;
pub mod subtitles;
pub mod transfer;
#[cfg(not(target_os = "android"))]
pub mod updater;

#[cfg(not(target_os = "android"))]
pub use engine::Engine;

#[cfg(target_os = "android")]
pub mod platform {
    pub fn media_tool(name: &str) -> std::path::PathBuf {
        std::env::current_exe()
            .expect("Android native library path")
            .with_file_name(format!("lib{name}.so"))
    }
}
