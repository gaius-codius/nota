use super::*;

/// A base URL is read into its host, port and path, with the path's
/// closing slash dropped and port 80 the default.
#[test]
fn a_base_url_is_read_into_its_parts() {
    let cases = [
        ("http://localhost:11434/v1", "localhost", 11434, "/v1"),
        ("HTTP://gpu-box.local/v1/", "gpu-box.local", 80, "/v1"),
        ("http://10.0.0.2:8080", "10.0.0.2", 8080, ""),
        ("http://[::1]:8080/api/v1", "[::1]", 8080, "/api/v1"),
        ("http://[2001:db8::1]", "[2001:db8::1]", 80, ""),
    ];
    for (url, host, port, base) in cases {
        let endpoint = Endpoint::parse(url).unwrap();
        let expected = Endpoint {
            host: host.to_owned(),
            port,
            base: base.to_owned(),
        };
        assert_eq!(endpoint, expected, "{url}");
    }
}

/// A URL nota can't use is refused with the reason: TLS and keys wait
/// for Settings, and nothing that could break the request's head gets in.
#[test]
fn a_url_nota_cant_use_is_refused() {
    let cases = [
        ("https://api.example.com/v1", UrlError::Https),
        ("ftp://example.com", UrlError::NotHttp),
        ("localhost:8080", UrlError::NotHttp),
        ("http://user:key@example.com/v1", UrlError::Credentials),
        ("http:///v1", UrlError::BadHost),
        ("http://exa mple.com", UrlError::BadHost),
        ("http://example.com\r\nX: y", UrlError::BadHost),
        ("http://[::1", UrlError::BadHost),
        ("http://[nope]:80", UrlError::BadHost),
        ("http://[::1]x", UrlError::BadHost),
        ("http://example.com:0", UrlError::BadPort),
        ("http://example.com:99999", UrlError::BadPort),
        ("http://example.com:", UrlError::BadPort),
        ("http://example.com/v1 HTTP/1.1\r\n", UrlError::BadPath),
        ("http://example.com/v1?key=x", UrlError::BadPath),
    ];
    for (url, refused) in cases {
        assert_eq!(Endpoint::parse(url), Err(refused), "{url:?}");
    }
    let long = format!("http://example.com/{}", "a".repeat(MAX_URL_LEN));
    assert_eq!(Endpoint::parse(&long), Err(UrlError::TooLong));
}

/// The Host header names the port unless it's HTTP's own, and questions
/// go under the base path.
#[test]
fn the_request_names_the_host_and_the_api_path() {
    let endpoint = Endpoint::parse("http://gpu-box:8080/v1").unwrap();
    assert_eq!(endpoint.host_header(), "gpu-box:8080");
    assert_eq!(endpoint.chat_path(), "/v1/chat/completions");
    let endpoint = Endpoint::parse("http://[::1]").unwrap();
    assert_eq!(endpoint.host_header(), "[::1]");
    assert_eq!(endpoint.bare_host(), "::1");
    assert_eq!(endpoint.chat_path(), "/chat/completions");
    assert_eq!(endpoint.to_string(), "http://[::1]:80");
}

/// The engines screen names a server by its host and port, the port
/// given even when it's HTTP's own, and the host as written.
#[test]
fn a_server_is_named_by_its_host_and_port() {
    let endpoint = Endpoint::parse("http://localhost:8002/v1").unwrap();
    assert_eq!(endpoint.authority(), "localhost:8002");
    assert_eq!(endpoint.host(), "localhost");
    let endpoint = Endpoint::parse("http://[::1]/v1").unwrap();
    assert_eq!(endpoint.authority(), "[::1]:80");
    assert_eq!(endpoint.host(), "[::1]");
}

/// A server listening takes a connection; once its port is closed, it
/// doesn't.
#[test]
fn a_server_takes_connections_only_while_it_listens() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint = Endpoint::parse(&format!("http://localhost:{port}/v1")).unwrap();
    let limit = Duration::from_secs(5);
    assert!(endpoint.takes_connections(limit));
    // Nothing listens on the port once the listener is dropped.
    drop(listener);
    assert!(!endpoint.takes_connections(limit));
}

/// A server taken to be on this machine is reached only at a loopback
/// address: an address that isn't one is passed over, though something
/// listens there. (On Linux a connection to 0.0.0.0 reaches this machine,
/// at an address that isn't loopback.)
#[test]
fn a_server_here_is_reached_only_at_a_loopback_address() {
    let listener = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let limit = Duration::from_secs(5);
    assert!(connect_now("0.0.0.0", port, Place::Cloud, limit).is_ok());
    assert!(connect_now("0.0.0.0", port, Place::Local, limit).is_err());
    assert!(connect_now("127.0.0.1", port, Place::Local, limit).is_ok());
}

/// A URL as long as the limit is read, not refused as too long.
#[test]
fn a_url_at_the_limit_is_read() {
    let start = "http://example.com/";
    let path = "a".repeat(MAX_URL_LEN - start.len());
    let url = format!("{start}{path}");
    assert_eq!(url.len(), MAX_URL_LEN);
    assert_eq!(
        Endpoint::parse(&url),
        Ok(Endpoint {
            host: "example.com".to_owned(),
            port: 80,
            base: format!("/{path}"),
        })
    );
}

/// Each refusal says what's wrong with the address in words the user can
/// act on.
#[test]
fn a_refused_url_says_why() {
    let said: Vec<_> = [
        UrlError::Https,
        UrlError::NotHttp,
        UrlError::Credentials,
        UrlError::BadHost,
        UrlError::BadPort,
        UrlError::BadPath,
        UrlError::TooLong,
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    assert_eq!(
        said,
        [
            "https isn't supported yet: use an http:// address",
            "the address must start with http://",
            "the address can't hold a user name or password",
            "the address has no host name, or one that isn't valid",
            "the address's port isn't a number from 1 to 65535",
            "the address's path has characters that aren't allowed",
            "the address is too long",
        ]
    );
}

/// Every server error that wraps another gives it as its source, so the
/// reason can be followed to what failed.
#[test]
fn a_wrapped_error_is_the_source() {
    let wrapping = [
        EndpointError::Unreachable("localhost:1".to_owned(), io::Error::other("refused")),
        EndpointError::Spawn(io::Error::other("no threads")),
        EndpointError::Connection(HttpError::BadHead("no status")),
        EndpointError::Unreadable(HttpError::TooLong("body")),
        EndpointError::Reply(ReplyError::CutShort),
    ];
    let sources: Vec<_> = wrapping
        .iter()
        .map(|e| e.source().map(ToString::to_string))
        .collect();
    assert_eq!(
        sources,
        [
            Some("refused".to_owned()),
            Some("no threads".to_owned()),
            Some(HttpError::BadHead("no status").to_string()),
            Some(HttpError::TooLong("body").to_string()),
            Some(ReplyError::CutShort.to_string()),
        ]
    );
    assert!(EndpointError::Failed(500).source().is_none());
}
