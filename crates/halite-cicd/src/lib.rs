//! halite-cicd: the Halite CI/CD control plane: web dashboard, agent hub, jobs.

pub mod assets;
pub mod config;
pub mod db;
pub mod web;

pub use config::Config;
pub use web::{AppState, router};
