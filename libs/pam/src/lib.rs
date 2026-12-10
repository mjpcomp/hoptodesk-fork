#![allow(non_camel_case_types)]
#![allow(clippy::trivially_copy_pass_by_ref)]

pub use pam_sys;

mod conv;
mod enums;
mod functions;
mod types;

pub use crate::{enums::*, functions::*, types::*};

#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "module")]
pub mod module;

pub use crate::{conv::Conversation, enums::*};

#[cfg(feature = "client")]
pub use client::Client;

#[cfg(feature = "module")]
pub use module::PamModule;
