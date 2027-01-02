//! External service integrations for Stick: headless browser over CDP,
//! Google Workspace (OAuth/Gmail/Calendar/Drive/Docs/Sheets), generic IMAP/SMTP
//! mailbox, and MCP client (stdio + HTTP with egress pinning and config pins).

#![deny(unsafe_code)]

pub mod a2a;
pub mod appapi;
pub mod base64;
pub mod bills;
pub mod browser;
pub mod caldav;
pub mod contacts;
pub mod desktop;
pub mod filelinks;
pub mod google;
pub mod handover;
pub mod home;
pub mod home_control;
pub mod hook;
pub mod imap;
pub mod itinerary;
pub mod mcp;
pub mod mcp_auth;
pub mod mcp_oauth;
pub mod mcpserve;
pub mod microsoft;
pub mod otlp;
pub mod pc;
pub mod spotify;
pub mod wayland;
