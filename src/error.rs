use std::{fmt, sync::Mutex};

use thiserror::Error;

static HANDLE_INIT_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// Record and log the cause of a handle initialization failure.
pub(crate) fn handle_init_error(cause: impl fmt::Display) -> RouteOpError {
    let cause = cause.to_string();
    log::error!("Failed to initialize route handle: {cause}");
    if let Ok(mut slot) = HANDLE_INIT_ERROR.lock() {
        *slot = Some(cause);
    }
    RouteOpError::HandleInitError
}

/// Return the cause of the most recent [`RouteOpError::HandleInitError`].
pub fn last_handle_init_error() -> Option<String> {
    HANDLE_INIT_ERROR.lock().ok().and_then(|slot| slot.clone())
}

#[derive(Error, Debug)]
pub enum Error {
    #[error("Network error: {0}")]
    NetworkError(#[from] reqwest::Error),
    #[error("IO error: {0}")]
    IOError(#[from] std::io::Error),
    #[error("Cache error: {0}")]
    CacheError(#[from] CacheError),
    #[error("Invalid source data: {0}")]
    InvalidSourceData(String),
    #[error("Invalid target")]
    InvalidTarget,
    #[error("Route operation error: {0}")]
    RouteOpError(#[from] RouteOpError),
}

#[derive(Error, Debug)]
pub enum CacheError {
    #[error("cache IO error: {0}")]
    IOError(#[from] std::io::Error),
}

/// Error type for route table operation.
#[derive(Error, Debug)]
pub enum RouteOpError {
    #[error("route table IO error: {0}")]
    OpError(#[from] std::io::Error),
    #[error("cannot find system default gateway")]
    NoGatewayError,
    /// Handle creation failed; see [`last_handle_init_error`] for the cause.
    #[error("cannot create handle")]
    HandleInitError,
    #[error("failed to apply {failed} route(s)")]
    ApplyError { failed: usize },
    #[error("Get default interface error: {0}")]
    GetInterfaceError(String),
    #[error("Route Already exists")]
    RouteAlreadyExistsError,
    #[error("Route Not found")]
    RouteNotFoundError,
}

pub type Result<T> = std::result::Result<T, Error>;
