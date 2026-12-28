use anyhow::Result;
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
};

#[derive(Default, Clone)]
pub struct Site {
    pub base: String,
    pub pdf: Arc<Mutex<Vec<u8>>>,
    pub requests: Arc<Mutex<Vec<String>>>,
}

impl Site {
    pub fn new() -> Result<Self> {
        let sock = TcpListener::bind("127.0.0.1:0")?;
        let site = Self {
            base: format!("http://{}", sock.local_addr()?),
            ..Default::default()
        };
        let handle = site.clone();
        std::thread::spawn(move || {
            for mut stream in sock.incoming().flatten() {
                let fixture = handle.clone();
                std::thread::spawn(move || {
                    let mut raw = String::new();
                    loop {
                        let mut buf = [0u8; 8192];
                        let Ok(n) = stream.read(&mut buf) else { return };
                        if n == 0 {
                            return;
                        }
                        raw.push_str(&String::from_utf8_lossy(&buf[..n]));
                        if raw.contains("\r\n\r\n")
                            && (!raw.starts_with("POST") || raw.ends_with("ticket=fixture"))
                        {
                            break;
                        }
                    }
                    let path = raw.split_whitespace().nth(1).unwrap_or_default();
                    fixture.requests.lock().unwrap().push(path.to_owned());

                    let mut status = "200 OK";
                    let mut headers = "Content-Type: text/html";
                    let pdf = fixture.pdf.lock().unwrap().clone();
                    let data: &[u8] = match path {
                        "/page" => {
                            headers = "Content-Type: text/html\r\nSet-Cookie: fixture=yes; HttpOnly; SameSite=Lax; Path=/";
                            b"<title>sample</title><p>Hello</p>"
                        }
                        "/frame" => {
                            headers = "Content-Type: text/html\r\nSet-Cookie: fixture=yes; HttpOnly; SameSite=Lax; Path=/";
                            br#"<a style="display:block;padding:20px" href="/doc?inside">download</a>"#
                        }
                        "/doc?inside"
                            if raw.contains("Cookie: fixture=yes")
                                && raw
                                    .contains(&format!("Referer: {}/frame\r\n", fixture.base)) =>
                        {
                            headers = "Content-Type: application/pdf\r\nContent-Disposition: inline; filename=\"inside.pdf\"";
                            &pdf
                        }
                        "/redirect" => {
                            status = "302 Found";
                            headers = "Location: /doc?redirect";
                            b""
                        }
                        "/private" if !raw.to_ascii_lowercase().contains("referer:") => {
                            b"<title>private</title>"
                        }
                        "/html" => b"<title>HTML</title>",
                        "/fake.pdf" | "/login" => {
                            headers = "Content-Type: text/html\r\nContent-Disposition: attachment; filename=\"fake.pdf\"";
                            b"<html>Please log in</html>"
                        }
                        "/bad-mime" => {
                            headers = "Content-Type: application/pdf\r\nContent-Disposition: inline; filename=\"invalid.pdf\"";
                            b"<html>Not a PDF</html>"
                        }
                        "/broken.pdf" | "/pause.pdf" => {
                            let _=stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/pdf\r\nContent-Length: 500000\r\nConnection: close\r\n\r\n%PDF-");
                            std::thread::sleep(std::time::Duration::from_millis(
                                if path == "/pause.pdf" { 5000 } else { 60 },
                            ));
                            return;
                        }
                        "/office" => {
                            headers = "Content-Type: application/vnd.openxmlformats-officedocument.wordprocessingml.document\r\nContent-Disposition: attachment; filename=\"fixture.docx\"";
                            b"PK\x03\x04office"
                        }
                        _ if path.starts_with("/doc?")
                            && path != "/doc?inside"
                            && raw.contains("Cookie: fixture=yes")
                            && raw.contains(&format!("Referer: {}/page\r\n", fixture.base))
                            && (path != "/doc?post"
                                || raw.starts_with("POST ") && raw.ends_with("ticket=fixture")) =>
                        {
                            headers = "Content-Type: application/pdf\r\nContent-Disposition: inline; filename=\"fixture.pdf\"";
                            &pdf
                        }
                        "/denied.pdf" => {
                            status = "403 Forbidden";
                            b"forbidden"
                        }
                        _ => {
                            status = "404 Not Found";
                            b"not found"
                        }
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\n{headers}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data.len()
                    );
                    let _ = stream.write_all(data);
                });
            }
        });
        Ok(site)
    }
}
