//! Local gateway: domain/application depend on ports, concrete adapters are wired by bootstrap.
pub mod adapters;
pub mod application;
pub mod bootstrap;
pub mod config;
pub mod domain;
pub mod logging;
pub mod ports;
mod private_state;
