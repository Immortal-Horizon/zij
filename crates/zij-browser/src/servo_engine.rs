use crate::{
    BrowserRequest, MAX_RESOURCE_COUNT, MAX_RESPONSE_BYTES, PageSnapshot, ResourceBroker,
    ResourceRequest, ResourceResponse,
};
use dpi::PhysicalSize;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use servo::{
    JSValue, LoadStatus, NavigationRequest, RenderingContext, ServoBuilder, ServoDelegate,
    SoftwareRenderingContext, WebResourceLoad, WebResourceResponse, WebView, WebViewBuilder,
    WebViewDelegate,
};
use std::cell::RefCell;
use std::io::Read;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Browser-owned direct egress. The selected OS sandbox and host firewall are
/// the authority for network policy; this client deliberately allows loopback.
pub struct DirectResourceBroker {
    timeout: Duration,
}

impl DirectResourceBroker {
    pub fn new(timeout: Duration) -> Result<Self, String> {
        Ok(Self { timeout })
    }
}

impl ResourceBroker for DirectResourceBroker {
    fn fetch(&mut self, request: ResourceRequest) -> Result<ResourceResponse, String> {
        let url = request.validate()?;
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(self.timeout)
            .build()
            .map_err(|error| format!("cannot create direct browser client: {error}"))?;
        let method_name = request.method.clone();
        let method = reqwest::Method::from_bytes(method_name.as_bytes())
            .map_err(|_| "browser resource method is invalid".to_owned())?;
        let mut outbound = client.request(method, url);
        if !request.body.is_empty() {
            outbound = outbound.body(request.body.clone());
        }
        for (name, value) in request.headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| "browser request header name is invalid".to_owned())?;
            let value = HeaderValue::from_str(&value)
                .map_err(|_| "browser request header value is invalid".to_owned())?;
            outbound = outbound.header(name, value);
        }
        let mut response =
            outbound.send().map_err(|error| format!("direct browser request failed: {error}"))?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_owned(),
                    value.to_str().map(str::to_owned).map_err(|_| {
                        "browser response contains a non-text header value".to_owned()
                    }),
                )
            })
            .map(|(name, value)| value.map(|value| (name, value)))
            .collect::<Result<Vec<_>, _>>()?;
        let mut body = Vec::new();
        response
            .by_ref()
            .take((MAX_RESPONSE_BYTES + 1) as u64)
            .read_to_end(&mut body)
            .map_err(|error| format!("cannot read direct browser response: {error}"))?;
        if body.len() > MAX_RESPONSE_BYTES {
            return Err(format!("browser resource exceeds {MAX_RESPONSE_BYTES} bytes"));
        }
        let response = ResourceResponse { status, headers, body };
        response.validate(&method_name)?;
        Ok(response)
    }
}

struct RetrievalDelegate<B> {
    broker: RefCell<B>,
    resource_count: RefCell<u16>,
    redirect_count: RefCell<u8>,
    response_bytes: RefCell<usize>,
    main_status: RefCell<Option<u16>>,
    failure: RefCell<Option<String>>,
}

impl<B: ResourceBroker> RetrievalDelegate<B> {
    fn fail(&self, reason: impl Into<String>) {
        let mut failure = self.failure.borrow_mut();
        if failure.is_none() {
            *failure = Some(reason.into());
        }
    }

    fn intercept(&self, load: WebResourceLoad) {
        let servo_url = load.request.url.as_url().clone();
        let method = load.request.method.as_str().to_owned();
        if !matches!(method.as_str(), "GET" | "HEAD") {
            self.fail(format!(
                "Servo-generated {method} resources are unavailable; use raw request mode"
            ));
            load.intercept(WebResourceResponse::new(servo_url)).cancel();
            return;
        }
        let mut resource_count = self.resource_count.borrow_mut();
        if *resource_count >= MAX_RESOURCE_COUNT {
            self.fail(format!("browser exceeded the resource limit of {MAX_RESOURCE_COUNT}"));
            load.intercept(WebResourceResponse::new(servo_url)).cancel();
            return;
        }
        *resource_count += 1;

        let mut redirect_count = self.redirect_count.borrow_mut();
        if load.request.is_redirect {
            *redirect_count = redirect_count.saturating_add(1);
        }
        let request = ResourceRequest {
            url: servo_url.to_string(),
            method: method.clone(),
            headers: load
                .request
                .headers
                .iter()
                .map(|(name, value)| {
                    (
                        name.as_str().to_owned(),
                        String::from_utf8_lossy(value.as_bytes()).into_owned(),
                    )
                })
                .collect(),
            body: Vec::new(),
            redirect_index: *redirect_count,
        };

        let response = match request.validate() {
            Ok(_) => self.broker.borrow_mut().fetch(request),
            Err(error) => Err(error),
        };
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                self.fail(error);
                load.intercept(WebResourceResponse::new(servo_url)).cancel();
                return;
            }
        };
        if let Err(error) = response.validate(&method) {
            self.fail(error);
            load.intercept(WebResourceResponse::new(servo_url)).cancel();
            return;
        }
        let Some(total_bytes) = self.response_bytes.borrow().checked_add(response.body.len())
        else {
            self.fail("browser response byte count overflowed");
            load.intercept(WebResourceResponse::new(servo_url)).cancel();
            return;
        };
        if total_bytes > MAX_RESPONSE_BYTES {
            self.fail(format!(
                "browser exceeded the total response limit of {MAX_RESPONSE_BYTES} bytes"
            ));
            load.intercept(WebResourceResponse::new(servo_url)).cancel();
            return;
        }
        *self.response_bytes.borrow_mut() = total_bytes;

        if load.request.is_for_main_frame {
            *self.main_status.borrow_mut() = Some(response.status);
        }
        let headers = match response_headers(&response.headers) {
            Ok(headers) => headers,
            Err(error) => {
                self.fail(error);
                load.intercept(WebResourceResponse::new(servo_url)).cancel();
                return;
            }
        };
        let status = match StatusCode::from_u16(response.status) {
            Ok(status) => status,
            Err(error) => {
                self.fail(format!("broker returned an invalid status: {error}"));
                load.intercept(WebResourceResponse::new(servo_url)).cancel();
                return;
            }
        };
        let mut intercepted = load
            .intercept(WebResourceResponse::new(servo_url).status_code(status).headers(headers));
        if !response.body.is_empty() {
            intercepted.send_body_data(response.body);
        }
        intercepted.finish();
    }
}

impl<B: ResourceBroker> WebViewDelegate for RetrievalDelegate<B> {
    fn request_navigation(&self, _webview: WebView, request: NavigationRequest) {
        if matches!(request.url.scheme(), "http" | "https") {
            request.allow();
        } else {
            self.fail(format!(
                "browser navigation scheme `{}` is not allowed",
                request.url.scheme()
            ));
            request.deny();
        }
    }

    fn load_web_resource(&self, _webview: WebView, load: WebResourceLoad) {
        self.intercept(load);
    }
}

impl<B: ResourceBroker> ServoDelegate for RetrievalDelegate<B> {
    fn load_web_resource(&self, load: WebResourceLoad) {
        self.intercept(load);
    }
}

fn response_headers(entries: &[(String, String)]) -> Result<HeaderMap, String> {
    let mut headers = HeaderMap::new();
    for (name, value) in entries {
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| "broker returned an invalid response header name".to_owned())?;
        let value = HeaderValue::from_str(value)
            .map_err(|_| "broker returned an invalid response header value".to_owned())?;
        headers.append(name, value);
    }
    Ok(headers)
}

/// Retrieve one page through Servo while routing every HTTP resource through
/// the supplied broker. The caller must launch this function inside the
/// platform's verified sandbox; Servo's interception API alone is not a
/// network sandbox and unsupported protocols must remain blocked by the OS.
pub fn retrieve_with_servo<B: ResourceBroker + 'static>(
    request: BrowserRequest,
    mut broker: B,
) -> Result<PageSnapshot, String> {
    let parsed_url = request.validate()?;
    if request.method == "HEAD" {
        let response = broker.fetch(ResourceRequest {
            url: parsed_url.to_string(),
            method: "HEAD".into(),
            headers: Vec::new(),
            body: Vec::new(),
            redirect_index: 0,
        })?;
        response.validate("HEAD")?;
        let snapshot = PageSnapshot {
            requested_url: request.url.clone(),
            final_url: parsed_url.to_string(),
            status: response.status,
            title: String::new(),
            text: String::new(),
            resource_count: 1,
        };
        snapshot.validate(&request)?;
        return Ok(snapshot);
    }
    ensure_crypto_provider()?;
    let deadline = Instant::now() + Duration::from_millis(request.timeout_ms);
    let delegate = Rc::new(RetrievalDelegate {
        broker: RefCell::new(broker),
        resource_count: RefCell::new(0),
        redirect_count: RefCell::new(0),
        response_bytes: RefCell::new(0),
        main_status: RefCell::new(None),
        failure: RefCell::new(None),
    });
    let servo = ServoBuilder::default().build();
    servo.set_delegate(delegate.clone());
    let rendering_context: Rc<dyn RenderingContext> = Rc::new(
        SoftwareRenderingContext::new(PhysicalSize { width: 1, height: 1 })
            .map_err(|error| format!("failed to create Servo rendering context: {error:?}"))?,
    );
    let webview = WebViewBuilder::new(&servo, rendering_context)
        .delegate(delegate.clone())
        .url(parsed_url.clone())
        .build();

    loop {
        if let Some(error) = delegate.failure.borrow().clone() {
            return Err(error);
        }
        match webview.load_status() {
            LoadStatus::Complete => break,
            LoadStatus::Stopped => return Err("Servo stopped before the page completed".into()),
            LoadStatus::Started | LoadStatus::HeadParsed => {}
        }
        if Instant::now() >= deadline {
            return Err("browser retrieval timed out".into());
        }
        servo.spin_event_loop();
        std::thread::sleep(Duration::from_millis(1));
    }

    let result = Rc::new(RefCell::new(None));
    let result_callback = Rc::clone(&result);
    webview.evaluate_javascript(
        "JSON.stringify({title: document.title, text: document.body?.innerText || ''})",
        move |value| *result_callback.borrow_mut() = Some(value),
    );
    loop {
        if result.borrow().is_some() {
            break;
        }
        if Instant::now() >= deadline {
            return Err("browser page extraction timed out".into());
        }
        servo.spin_event_loop();
        std::thread::sleep(Duration::from_millis(1));
    }
    if let Some(error) = delegate.failure.borrow().clone() {
        return Err(error);
    }
    let value = result.borrow_mut().take().expect("JavaScript result was observed");
    let value = value.map_err(|error| format!("failed to extract page text: {error:?}"))?;
    let JSValue::String(value) = value else {
        return Err("Servo returned an unexpected page extraction result".into());
    };
    let extracted: ExtractedPage = serde_json::from_str(&value)
        .map_err(|error| format!("Servo returned malformed page data: {error}"))?;
    let mut text = extracted.text;
    truncate_utf8(&mut text, request.max_text_bytes);
    let snapshot = PageSnapshot {
        requested_url: request.url.clone(),
        final_url: webview.url().map_or_else(|| request.url.clone(), |url| url.to_string()),
        status: delegate.main_status.borrow().unwrap_or(200),
        title: extracted.title,
        text,
        resource_count: *delegate.resource_count.borrow(),
    };
    snapshot.validate(&request)?;
    Ok(snapshot)
}

fn ensure_crypto_provider() -> Result<(), String> {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    rustls::crypto::CryptoProvider::get_default()
        .map(|_| ())
        .ok_or_else(|| "Servo requires a process-wide TLS crypto provider".to_owned())
}

#[derive(serde::Deserialize)]
struct ExtractedPage {
    title: String,
    text: String,
}

fn truncate_utf8(value: &mut String, max_bytes: usize) {
    if value.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ResourceResponse;

    #[derive(Clone, Default)]
    struct HeadBroker(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

    impl ResourceBroker for HeadBroker {
        fn fetch(&mut self, request: ResourceRequest) -> Result<ResourceResponse, String> {
            self.0.lock().expect("request lock").push(request.method);
            Ok(ResourceResponse { status: 204, headers: Vec::new(), body: Vec::new() })
        }
    }

    #[test]
    fn head_uses_only_the_broker_and_returns_metadata() {
        let broker = HeadBroker::default();
        let recorded = std::sync::Arc::clone(&broker.0);
        let request = BrowserRequest {
            url: "https://example.org/".into(),
            method: "HEAD".into(),
            body: None,
            timeout_ms: 1000,
            max_text_bytes: 128,
        };

        let snapshot = retrieve_with_servo(request, broker).expect("HEAD retrieval");

        assert_eq!(snapshot.status, 204);
        assert_eq!(snapshot.resource_count, 1);
        assert!(snapshot.text.is_empty());
        assert_eq!(*recorded.lock().expect("request lock"), ["HEAD"]);
    }

    #[test]
    fn direct_fetches_loopback_without_application_scope_filtering() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind local fixture");
        let address = listener.local_addr().expect("fixture address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept local request");
            let mut request = [0; 1024];
            let _ = stream.read(&mut request).expect("read local request");
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nlocal",
                )
                .expect("write local response");
        });
        let mut broker = DirectResourceBroker::new(Duration::from_secs(2)).expect("direct broker");
        let response = broker
            .fetch(ResourceRequest {
                url: format!("http://{address}/"),
                method: "GET".into(),
                headers: Vec::new(),
                body: Vec::new(),
                redirect_index: 0,
            })
            .expect("private scope allows loopback");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"local");
        server.join().expect("fixture server");
    }

    #[test]
    fn raw_request_does_not_follow_redirects() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let destination = TcpListener::bind(("127.0.0.1", 0)).expect("bind redirect target");
        let destination_address = destination.local_addr().expect("redirect target address");
        destination.set_nonblocking(true).expect("set redirect target nonblocking");

        let source = TcpListener::bind(("127.0.0.1", 0)).expect("bind redirect source");
        let source_address = source.local_addr().expect("redirect source address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = source.accept().expect("accept raw request");
            let mut request = [0; 1024];
            let _ = stream.read(&mut request).expect("read raw request");
            let response = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://{destination_address}/next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(response.as_bytes()).expect("write redirect response");
        });

        let mut broker = DirectResourceBroker::new(Duration::from_secs(2)).expect("direct broker");
        let response = broker
            .fetch(ResourceRequest {
                url: format!("http://{source_address}/start"),
                method: "GET".into(),
                headers: Vec::new(),
                body: Vec::new(),
                redirect_index: 0,
            })
            .expect("receive redirect without following it");
        server.join().expect("redirect source server");

        assert_eq!(response.status, 302);
        let redirected = destination.accept();
        assert!(matches!(
            redirected,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
        ));
    }

    #[test]
    fn get_renders_a_page_using_only_brokered_get_or_head_requests() {
        #[derive(Clone, Default)]
        struct PageBroker(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

        impl ResourceBroker for PageBroker {
            fn fetch(&mut self, request: ResourceRequest) -> Result<ResourceResponse, String> {
                self.0.lock().expect("request lock").push(request.method.clone());
                let body = if request.url == "https://example.org/" && request.method == "GET" {
                    b"<!doctype html><title>brokered page</title><main>hello from the broker</main>"
                        .to_vec()
                } else {
                    Vec::new()
                };
                Ok(ResourceResponse {
                    status: if body.is_empty() { 204 } else { 200 },
                    headers: vec![("content-type".into(), "text/html; charset=utf-8".into())],
                    body,
                })
            }
        }

        let broker = PageBroker::default();
        let recorded = std::sync::Arc::clone(&broker.0);
        let request = BrowserRequest {
            url: "https://example.org/".into(),
            method: "GET".into(),
            body: None,
            timeout_ms: 10_000,
            max_text_bytes: 4096,
        };

        let snapshot = retrieve_with_servo(request, broker).expect("GET retrieval");

        assert_eq!(snapshot.status, 200);
        assert_eq!(snapshot.title, "brokered page");
        assert!(snapshot.text.contains("hello from the broker"));
        let methods = recorded.lock().expect("request lock");
        assert!(!methods.is_empty());
        assert!(methods.iter().all(|method| matches!(method.as_str(), "GET" | "HEAD")));
    }
}
