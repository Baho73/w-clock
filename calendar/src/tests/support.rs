//! Shared in-crate test helpers: a scripted, zero-network Transport.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::error::TransportError;
use crate::transport::{HttpRequest, HttpResponse, Transport};

pub(crate) const USER: &str = "user@example.test";
pub(crate) const PASSWORD: &str = "app-password-SECRET-42";

pub(crate) struct ScriptedTransport {
    responses: Mutex<VecDeque<Result<HttpResponse, TransportError>>>,
    requests: Mutex<Vec<HttpRequest>>,
}

pub(crate) type SharedTransport = Arc<ScriptedTransport>;

impl ScriptedTransport {
    pub(crate) fn new(
        responses: impl IntoIterator<Item = Result<HttpResponse, TransportError>>,
    ) -> SharedTransport {
        Arc::new(Self {
            responses: Mutex::new(responses.into_iter().collect()),
            requests: Mutex::new(Vec::new()),
        })
    }

    pub(crate) fn requests(&self) -> Vec<HttpRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub(crate) fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl Transport for ScriptedTransport {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.requests.lock().unwrap().push(request.clone());
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected extra transport request"))
    }
}

pub(crate) fn ok(body: impl Into<Vec<u8>>) -> Result<HttpResponse, TransportError> {
    Ok(HttpResponse::new(207, body))
}


pub(crate) fn multistatus(body: &str) -> Vec<u8> {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\">{body}</d:multistatus>"
    )
    .into_bytes()
}
