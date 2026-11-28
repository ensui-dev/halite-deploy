//! halite-cicd: the Halite CI/CD control plane: web dashboard, agent hub, jobs.

pub mod agents;
pub mod assets;
pub mod ca;
pub mod config;
pub mod db;
pub mod hub;
pub mod jobs;
pub mod web;

pub use config::Config;
pub use web::{AppState, router};
