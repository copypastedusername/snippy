//! Google Lens visual search via a one-shot loopback form handoff.
//!
//! Posting to `https://lens.google.com/v3/upload` directly from the backend leaves Google's
//! `__Secure-ENID` session cookie outside the user's browser, so the redirected search page can
//! render a broken thumbnail and stay stuck on loading skeletons. Serving a short-lived page on
//! `127.0.0.1` lets the user's default browser submit the multipart form itself, keeping its own
//! Google cookies, proxy/VPN routing, viewport size, and language.

use crate::config::Format;
use crate::imageops;
use base64::Engine;
use image::imageops::FilterType;
use image::RgbaImage;
use sha2::{Digest, Sha256};
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const UPLOAD_BASE_URL: &str = "https://lens.google.com/v3/upload";
const MAX_UPLOAD_SIDE: u32 = 1600;
const JPEG_QUALITY: u8 = 88;
const SERVER_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const CONN_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_REQUEST_BYTES: usize = 4096;
const HANDOFF_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; form-action https://lens.google.com; frame-ancestors 'none'";

static HANDOFF_COUNTER: AtomicU64 = AtomicU64::new(0);

fn scaled_dimensions(width: u32, height: u32, max_side: u32) -> (u32, u32) {
    if width <= max_side && height <= max_side {
        return (width, height);
    }
    if width >= height {
        let scaled_height = (u64::from(height) * u64::from(max_side) / u64::from(width)).max(1);
        (max_side, scaled_height as u32)
    } else {
        let scaled_width = (u64::from(width) * u64::from(max_side) / u64::from(height)).max(1);
        (scaled_width as u32, max_side)
    }
}

/// Resizes oversized captures to at most `MAX_UPLOAD_SIDE` on the longest side and encodes RGB JPEG
/// (compositing any transparent lasso background onto white).
fn prepare_jpeg(image: &RgbaImage) -> Result<(Vec<u8>, u32, u32), String> {
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 {
        return Err("Selection is empty".to_owned());
    }
    let (target_width, target_height) = scaled_dimensions(width, height, MAX_UPLOAD_SIDE);
    let owned;
    let source = if (target_width, target_height) == (width, height) {
        image
    } else {
        owned = image::imageops::resize(image, target_width, target_height, FilterType::Triangle);
        &owned
    };
    let jpeg = imageops::encode(source, Format::Jpeg, JPEG_QUALITY)?;
    Ok((jpeg, target_width, target_height))
}

fn generate_token() -> String {
    let a = RandomState::new().hash_one(HANDOFF_COUNTER.fetch_add(1, Ordering::Relaxed));
    let b = RandomState::new().hash_one(std::process::id());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut hasher = Sha256::new();
    hasher.update(a.to_le_bytes());
    hasher.update(b.to_le_bytes());
    hasher.update(nanos.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn build_handoff_html(jpeg: &[u8], width: u32, height: u32, now_ms: u128) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(jpeg);
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="referrer" content="no-referrer">
  <title>Opening Google Lens…</title>
  <style>
    :root {{ color-scheme: dark; }}
    body {{
      margin: 0;
      min-height: 100vh;
      display: grid;
      place-items: center;
      background: #18181b;
      color: #f4f4f5;
      font: 14px/1.5 "Segoe UI Variable Text", "Segoe UI", system-ui, sans-serif;
    }}
    main {{ text-align: center; padding: 24px; }}
    .spinner {{
      width: 24px;
      height: 24px;
      margin: 0 auto 12px;
      border: 2px solid #3f3f46;
      border-top-color: #60a5fa;
      border-radius: 50%;
      animation: spin 0.7s linear infinite;
    }}
    @keyframes spin {{ to {{ transform: rotate(360deg); }} }}
    .sr-only {{
      position: absolute;
      width: 1px;
      height: 1px;
      padding: 0;
      margin: -1px;
      overflow: hidden;
      clip: rect(0, 0, 0, 0);
      white-space: nowrap;
      border: 0;
    }}
    button {{
      margin-top: 12px;
      padding: 8px 16px;
      border: 1px solid #3f3f46;
      border-radius: 6px;
      background: #27272a;
      color: #f4f4f5;
      font: inherit;
      cursor: pointer;
    }}
    button:hover {{ background: #3f3f46; }}
  </style>
</head>
<body>
  <main>
    <div id="spinner" class="spinner" aria-hidden="true"></div>
    <p id="status">Opening Google Lens…</p>
    <form id="f" method="POST" enctype="multipart/form-data" action="{UPLOAD_BASE_URL}?re=df&amp;st={now_ms}&amp;ep=gisbubb">
      <input id="file" type="file" name="encoded_image" class="sr-only">
      <input type="hidden" name="processed_image_dimensions" value="{width},{height}">
      <button id="fallback" type="submit" hidden>Continue to Google Lens</button>
    </form>
  </main>
  <script>
    (function () {{
      try {{
        var raw = atob("{encoded}");
        var bytes = new Uint8Array(raw.length);
        for (var i = 0; i < raw.length; i += 1) bytes[i] = raw.charCodeAt(i);
        var dt = new DataTransfer();
        dt.items.add(new File([bytes], "snip.jpg", {{ type: "image/jpeg" }}));
        document.getElementById("file").files = dt.files;
        var form = document.getElementById("f");
        var vpw = Math.max(320, Math.round(window.innerWidth || 1280));
        var vph = Math.max(240, Math.round(window.innerHeight || 800));
        form.action = "{UPLOAD_BASE_URL}?re=df&st=" + Date.now() + "&vpw=" + vpw + "&vph=" + vph + "&ep=gisbubb";
        form.submit();
      }} catch (error) {{
        document.getElementById("spinner").hidden = true;
        document.getElementById("status").textContent = "Could not open Google Lens automatically.";
        document.getElementById("fallback").hidden = false;
      }}
    }})();
  </script>
</body>
</html>"#
    )
}

fn parse_request_line(request: &str) -> Option<(&str, &str)> {
    let line = request.lines().next()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?;
    let target = parts.next()?;
    let path = target.split('?').next().unwrap_or(target);
    Some((method, path))
}

fn headers_complete(bytes: &[u8]) -> bool {
    bytes.windows(4).any(|window| window == b"\r\n\r\n")
        || bytes.windows(2).any(|window| window == b"\n\n")
}

fn is_allowed_host(request: &str, expected_host: &str, port: u16) -> bool {
    let host_line = request.lines().skip(1).find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("host")
            .then_some(value.trim())
    });
    match host_line {
        None => true,
        Some(host) => {
            host.eq_ignore_ascii_case(expected_host)
                || host.eq_ignore_ascii_case(&format!("localhost:{port}"))
        }
    }
}

fn write_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: Option<&str>,
    csp: Option<&str>,
    body: &[u8],
) {
    let mut header = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n",
        body.len()
    );
    if let Some(content_type) = content_type {
        header.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    if let Some(csp) = csp {
        header.push_str(&format!("Content-Security-Policy: {csp}\r\n"));
    }
    header.push_str("\r\n");
    let _ = stream.write_all(header.as_bytes());
    if !body.is_empty() {
        let _ = stream.write_all(body);
    }
    let _ = stream.flush();
    // Send a clean TCP FIN so browsers never interpret unread socket teardown as a reset.
    let _ = stream.shutdown(Shutdown::Write);
}

fn handle_client(
    mut stream: TcpStream,
    expected_host: &str,
    port: u16,
    expected_path: &str,
    html: &[u8],
) -> bool {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(CONN_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CONN_TIMEOUT));

    let mut buffer = [0_u8; MAX_REQUEST_BYTES];
    let mut len = 0_usize;
    while len < buffer.len() {
        match stream.read(&mut buffer[len..]) {
            Ok(0) => break,
            Ok(read) => {
                len += read;
                if headers_complete(&buffer[..len]) {
                    break;
                }
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut =>
            {
                break;
            }
            Err(_) => return false,
        }
    }
    if len == 0 {
        return false;
    }

    let request = String::from_utf8_lossy(&buffer[..len]);
    let Some((method, path)) = parse_request_line(&request) else {
        write_response(&mut stream, "400 Bad Request", None, None, &[]);
        return false;
    };
    if !is_allowed_host(&request, expected_host, port) {
        write_response(&mut stream, "403 Forbidden", None, None, &[]);
        return false;
    }

    if path == expected_path && method == "GET" {
        write_response(
            &mut stream,
            "200 OK",
            Some("text/html; charset=utf-8"),
            Some(HANDOFF_CSP),
            html,
        );
        return true;
    }
    if path == expected_path && method == "HEAD" {
        write_response(
            &mut stream,
            "200 OK",
            Some("text/html; charset=utf-8"),
            Some(HANDOFF_CSP),
            &[],
        );
        return false;
    }
    if path == "/favicon.ico" && (method == "GET" || method == "HEAD") {
        write_response(&mut stream, "204 No Content", None, None, &[]);
        return false;
    }
    write_response(&mut stream, "404 Not Found", None, None, &[]);
    false
}

fn serve_handoff(listener: TcpListener, port: u16, expected_path: String, html: Vec<u8>) {
    let expected_host = format!("127.0.0.1:{port}");
    let deadline = Instant::now() + SERVER_IDLE_TIMEOUT;
    loop {
        if Instant::now() >= deadline {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if handle_client(stream, &expected_host, port, &expected_path, &html) {
                    break;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => break,
        }
    }
}

/// Starts a one-shot loopback HTTP page that auto-submits `image` to Google Lens from the user's
/// default browser, keeping the JPEG strictly in memory.
pub fn start_handoff(image: &RgbaImage) -> Result<String, String> {
    let (jpeg, width, height) = prepare_jpeg(image)?;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let token = generate_token();
    let html = build_handoff_html(&jpeg, width, height, now_ms).into_bytes();

    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|error| format!("Could not start the Google Lens handoff: {error}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("Could not configure the Google Lens handoff: {error}"))?;
    let port = listener
        .local_addr()
        .map_err(|error| format!("Could not read the Google Lens handoff port: {error}"))?
        .port();
    let expected_path = format!("/{token}");
    let url = format!("http://127.0.0.1:{port}{expected_path}");

    std::thread::Builder::new()
        .name("snippy-lens-handoff".to_owned())
        .spawn(move || serve_handoff(listener, port, expected_path, html))
        .map_err(|error| format!("Could not launch the Google Lens handoff: {error}"))?;

    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage;
    use image::Rgba;

    fn http_get_with_host(url: &str, host_override: Option<&str>) -> String {
        let addr = url
            .strip_prefix("http://")
            .and_then(|rest| rest.split('/').next())
            .expect("loopback host:port");
        let path = url
            .strip_prefix("http://")
            .and_then(|rest| rest.find('/').map(|idx| &rest[idx..]))
            .unwrap_or("/");
        let host = host_override.unwrap_or(addr);
        let mut stream = TcpStream::connect(addr).expect("connect to handoff server");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set read timeout");
        let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).expect("write request");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("read response");
        response
    }

    fn http_get(url: &str) -> String {
        http_get_with_host(url, None)
    }

    #[test]
    fn downscale_respects_max_side_and_aspect_ratio() {
        assert_eq!(scaled_dimensions(3200, 1600, 1600), (1600, 800));
        assert_eq!(scaled_dimensions(1200, 3200, 1600), (600, 1600));
        assert_eq!(scaled_dimensions(5000, 1, 1600), (1600, 1));
    }

    #[test]
    fn small_images_are_not_upscaled() {
        assert_eq!(scaled_dimensions(640, 480, 1600), (640, 480));
        assert_eq!(scaled_dimensions(1600, 900, 1600), (1600, 900));
    }

    #[test]
    fn handoff_html_embeds_base64_jpeg_dimensions_and_no_referrer() {
        let fake_jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        let encoded = base64::engine::general_purpose::STANDARD.encode(fake_jpeg);
        let html = build_handoff_html(&fake_jpeg, 320, 200, 1_700_000_000_000);
        assert!(html.contains(r#"<meta name="referrer" content="no-referrer">"#));
        assert!(html.contains(&format!(r#"atob("{encoded}")"#)));
        assert!(html.contains(r#"name="processed_image_dimensions" value="320,200""#));
        assert!(html.contains(r#"name="encoded_image" class="sr-only""#));
        assert!(!html.contains(r#"name="encoded_image" hidden"#));
        assert!(html.contains("https://lens.google.com/v3/upload"));
    }

    #[test]
    fn handoff_server_serves_token_once_ignores_favicon_and_rejects_wrong_paths() {
        let image = RgbaImage::from_pixel(64, 48, Rgba([30, 120, 210, 255]));
        let url = start_handoff(&image).expect("start handoff");
        assert!(storage::validate_web_url(&url).is_ok());

        let base = &url[..url.rfind('/').expect("token separator")];
        let wrong = http_get(&format!("{base}/wrong-token"));
        assert!(wrong.starts_with("HTTP/1.1 404 Not Found"), "got: {wrong}");

        let favicon = http_get(&format!("{base}/favicon.ico"));
        assert!(
            favicon.starts_with("HTTP/1.1 204 No Content"),
            "got: {favicon}"
        );

        let forbidden = http_get_with_host(&url, Some("evil.example"));
        assert!(
            forbidden.starts_with("HTTP/1.1 403 Forbidden"),
            "got: {forbidden}"
        );

        let page = http_get(&url);
        assert!(page.starts_with("HTTP/1.1 200 OK"), "got: {page}");
        assert!(page.contains("Cache-Control: no-store"));
        assert!(page.contains("Content-Security-Policy:"));
        assert!(page.contains("form-action https://lens.google.com"));
        assert!(page.contains("https://lens.google.com/v3/upload"));
        assert!(page.contains(r#"value="64,48""#));

        // The server shuts down right after serving the token once.
        let addr = url
            .strip_prefix("http://")
            .and_then(|rest| rest.split('/').next())
            .expect("loopback host:port");
        let mut closed = false;
        for _ in 0..20 {
            if TcpStream::connect(addr).is_err() {
                closed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(closed, "handoff listener stayed open after serving the token");
    }
}
