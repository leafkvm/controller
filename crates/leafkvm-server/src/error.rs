// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The wire `Error` (common.proto): what every failed request answers,
//! over the protobuf transports and the plain HTTP endpoints alike. A
//! failure a client can act on carries its [`proto::ErrorCode`]: put a
//! [`Coded`] anywhere in the eyre chain and [`report`] finds it.

use color_eyre::eyre;
use leafkvm_common::proto::{self, ErrorCode};

/// An error with a code for the client, as the cause itself or as
/// `wrap_err` context on top of it.
#[derive(Debug)]
pub struct Coded {
    pub code: ErrorCode,
    pub message: String,
}

impl Coded {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Coded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Coded {}

/// The code of the first coded error in `e`'s chain; UNSPECIFIED without
/// one.
pub fn code_of(e: &eyre::Report) -> ErrorCode {
    if let Some(coded) = e.downcast_ref::<Coded>() {
        return coded.code;
    }
    e.chain()
        .find_map(|cause| cause.downcast_ref::<Coded>().map(|coded| coded.code))
        .unwrap_or(ErrorCode::Unspecified)
}

pub fn new(code: ErrorCode, message: &str, detail: impl Into<String>) -> proto::Error {
    proto::Error {
        message: message.to_string(),
        detail: detail.into(),
        code: code as i32,
    }
}

pub fn report(message: &str, e: &eyre::Report) -> proto::Error {
    new(code_of(e), message, format!("{e:#}"))
}
