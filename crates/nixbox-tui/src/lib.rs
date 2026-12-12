mod app;
mod handlers;
mod migration;
mod nav;
mod nixos;
mod ops;
mod options;
mod repository;
mod shortcuts;
mod state;
mod theme;
mod ui;
mod vim;

pub use app::{run, run_with_config};
