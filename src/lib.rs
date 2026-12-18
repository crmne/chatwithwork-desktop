//! Chat with Work Desktop.
//!
//! `cww` shares chosen folders with Chat with Work through MCP tools, over a
//! WebSocket it opens itself: four read-only tools, tools that change files
//! in the folders where the user allows changes, and commands where they also
//! allow those (Linux and macOS), each change and run approved. See docs/threat-model.md for the
//! threat model and PROTOCOL.md for the wire protocol.

pub mod account_settings;
pub mod audit;
pub mod auth;
pub mod bots;
pub mod browser;
pub mod browsing;
pub mod chat_cache;
pub mod chat_files;
pub mod chats;
pub mod coding;
pub mod commands;
pub mod config;
pub mod control;
pub mod crash_reports;
pub mod daemon;
pub mod dictation;
pub mod error;
pub mod exclusions;
pub mod fetch;
pub mod limits;
pub mod logging;
pub mod notification_delivery;
pub mod notification_presence;
pub mod notifications;
pub mod paths;
pub mod people;
pub mod plans;
pub mod policy;
pub mod printing;
pub mod projects;
pub mod proxy;
pub mod reach;
pub mod reader;
pub mod roots;
pub mod sandbox;
pub mod scans;
pub mod schedules;
pub mod service;
pub mod status;
pub mod templates;
pub mod tls;
pub mod tools;
pub mod trash;
pub mod tui;
pub mod tunnel;
pub mod unattended_asks;
#[cfg(windows)]
pub mod win;
pub mod workspace;
pub mod writer;

#[cfg(all(test, unix))]
mod test_process;
