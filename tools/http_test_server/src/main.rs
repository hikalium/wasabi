//! A simple HTTP server for tests/http_get.rs.
//!
//! QEMU runs this program once per TCP connection that the guest opens
//! to 10.0.2.100:80 (see the guestfwd option in scripts/launch_qemu.sh),
//! with the connection on stdin and stdout. It reads one request,
//! answers "GET /hello" for the right host with 200 and anything else
//! with 404, and exits, which closes the connection.
use std::io::BufRead;
use std::io::Write;

/// Read the request line and the header fields up to the empty line
/// that ends them, and return the request line and the Host field.
fn read_request(input: impl BufRead) -> std::io::Result<(String, String)> {
    let mut lines = input.lines();
    let request_line = lines.next().transpose()?.unwrap_or_default();
    let mut host = String::new();
    for line in lines {
        let line = line?;
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("Host:") {
            host = value.trim().to_string();
        }
    }
    Ok((request_line.trim_end_matches('\r').to_string(), host))
}

fn respond(request_line: &str, host: &str) -> &'static str {
    if request_line == "GET /hello HTTP/1.1" && host == "10.0.2.100" {
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/plain\r\n\
         \r\n\
         hello from the test server\n"
    } else {
        "HTTP/1.1 404 Not Found\r\n\
         Content-Type: text/plain\r\n\
         \r\n\
         not found\n"
    }
}

fn main() -> std::io::Result<()> {
    let (request_line, host) = read_request(std::io::stdin().lock())?;
    let mut out = std::io::stdout().lock();
    out.write_all(respond(&request_line, &host).as_bytes())?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_hello_for_the_right_host_only() {
        let request = "GET /hello HTTP/1.1\r\n\
                       Host: 10.0.2.100\r\n\
                       Connection: close\r\n\
                       \r\n";
        let (line, host) = read_request(request.as_bytes()).unwrap();
        assert!(respond(&line, &host).starts_with("HTTP/1.1 200 OK\r\n"));
        let request = "GET /hello HTTP/1.1\r\nHost: example.com\r\n\r\n";
        let (line, host) = read_request(request.as_bytes()).unwrap();
        assert!(respond(&line, &host).starts_with("HTTP/1.1 404 "));
        let request = "GET /nowhere HTTP/1.1\r\nHost: 10.0.2.100\r\n\r\n";
        let (line, host) = read_request(request.as_bytes()).unwrap();
        assert!(respond(&line, &host).starts_with("HTTP/1.1 404 "));
    }
}
