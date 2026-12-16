use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread;

pub fn models(body: &'static str) -> String {
    pages(&[("/v1/models", 200, body)])
}

pub fn pages(pages: &[(&'static str, u16, &'static str)]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let pages = pages.to_vec();
    thread::spawn(move || {
        for (path, status, body) in pages {
            let (mut stream, _) = listener.accept().unwrap();
            let mut lines = BufReader::new(&stream).lines().map(Result::unwrap);
            assert_eq!(lines.next().unwrap(), format!("GET {path} HTTP/1.1"));
            let headers = lines
                .take_while(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if path.contains("after_id") {
                let headers = headers.to_ascii_lowercase();
                assert!(headers.contains("anthropic-version: 2023-06-01"));
                assert!(headers.contains("x-api-key: fixture"));
            }
            write!(stream,"HTTP/1.1 {status} fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    url
}
