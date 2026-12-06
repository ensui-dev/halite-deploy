//! halite-deploy: the Halite Deploy control plane: web dashboard, agent hub, jobs.

pub mod account_pages;
pub mod accounts;
pub mod agents;
pub mod api;
pub mod assets;
pub mod audit;
pub mod auto_deploy;
pub mod auto_promote;
pub mod backup;
pub mod ca;
pub mod chains;
pub mod config;
pub mod db;
pub mod deploys;
pub mod device_keys;
pub mod gates;
pub mod history;
pub mod hub;
pub mod jobs;
pub mod migrate;
pub mod project_pages;
pub mod projects;
pub mod promotion;
pub mod registry;
pub mod secrets;
pub mod servers;
pub mod signin;
pub mod sso;
pub mod status;
pub mod stream;
pub mod ui;
pub mod versions;
pub mod web;

pub use config::Config;
pub use web::{AppState, router};
