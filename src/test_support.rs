//! Minimal HTTP server used by unit tests to mock Capella and Couchbase Server responses.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

pub(crate) struct MockResponse {
    status: u16,
    body: String,
}

impl MockResponse {
    pub(crate) fn new(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
        }
    }
}

pub(crate) struct MockRequest {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) body: String,
    headers: HashMap<String, String>,
}

impl MockRequest {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

pub(crate) struct MockServer {
    endpoint: String,
    requests: Receiver<MockRequest>,
}

impl MockServer {
    pub(crate) fn start(responses: Vec<MockResponse>) -> Self {
        Self::start_with(|_| responses)
    }

    pub(crate) fn start_with(build_responses: impl FnOnce(u16) -> Vec<MockResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("failed to bind mock HTTP server");
        let port = listener
            .local_addr()
            .expect("failed to read mock server address")
            .port();
        let responses = build_responses(port);
        let (sender, requests) = mpsc::channel();

        thread::spawn(move || {
            for response in responses {
                let (mut stream, _) = listener
                    .accept()
                    .expect("mock server failed to accept connection");
                let request = read_request(&mut stream);
                let _ = sender.send(request);
                write_response(&mut stream, response);
            }
        });

        Self {
            endpoint: format!("http://127.0.0.1:{}", port),
            requests,
        }
    }

    pub(crate) fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub(crate) fn host_port(&self) -> &str {
        self.endpoint.trim_start_matches("http://")
    }

    pub(crate) fn next_request(&self) -> MockRequest {
        self.requests
            .recv_timeout(Duration::from_secs(10))
            .expect("mock server did not receive the expected request")
    }
}

fn read_request(stream: &mut TcpStream) -> MockRequest {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("failed to set mock server read timeout");

    let mut raw = Vec::new();
    let mut buffer = [0u8; 4096];
    let header_end = loop {
        let read = stream
            .read(&mut buffer)
            .expect("mock server failed to read request");
        assert!(read > 0, "connection closed before request headers");
        raw.extend_from_slice(&buffer[..read]);
        if let Some(index) = raw
            .windows(4)
            .position(|window| window == b"\r\n\r\n".as_slice())
        {
            break index + 4;
        }
    };

    let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().expect("mock server received an empty request");
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .expect("request line missing method")
        .to_string();
    let path = parts.next().expect("request line missing path").to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }

    let content_length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    while raw.len() < header_end + content_length {
        let read = stream
            .read(&mut buffer)
            .expect("mock server failed to read request body");
        assert!(read > 0, "connection closed before request body");
        raw.extend_from_slice(&buffer[..read]);
    }
    let body = String::from_utf8_lossy(&raw[header_end..header_end + content_length]).to_string();

    MockRequest {
        method,
        path,
        body,
        headers,
    }
}

fn write_response(stream: &mut TcpStream, response: MockResponse) {
    let reason = match response.status {
        200 => "OK",
        403 => "Forbidden",
        404 => "Not Found",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "Unknown",
    };
    let reply = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        response.status,
        reason,
        response.body.len(),
        response.body
    );
    stream
        .write_all(reply.as_bytes())
        .expect("mock server failed to write response");
    stream
        .flush()
        .expect("mock server failed to flush response");
}
