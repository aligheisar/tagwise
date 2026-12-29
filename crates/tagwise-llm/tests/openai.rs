use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread,
    time::Duration,
};
use tagwise_llm::{Cancel, Config, Message, OpenAi, Provider, Request, Role};

#[test]
fn uses_configured_base_path_and_bearer_auth_for_json_requests() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/gateway/v1", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        for (request_line, response) in [
            (
                "GET /gateway/v1/models HTTP/1.1",
                r#"{"data":[{"id":"test-model"}]}"#,
            ),
            (
                "POST /gateway/v1/chat/completions HTTP/1.1",
                r#"{"choices":[{"finish_reason":"stop","message":{"content":"{\"action\":\"summary\"}"}}]}"#,
            ),
        ] {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim_end(), request_line);
            let mut auth = false;
            let mut length = 0;
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line.trim().is_empty() {
                    break;
                }
                let (name, value) = line.split_once(':').unwrap();
                if name.eq_ignore_ascii_case("authorization") {
                    auth = value.trim() == "Bearer fixture-key";
                } else if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
            }
            assert!(auth);
            if length > 0 {
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(body["model"], "test-model");
                assert_eq!(body["response_format"]["type"], "json_object");
                assert!(
                    body["messages"][0]["content"]
                        .as_str()
                        .unwrap()
                        .contains("summary")
                );
            }
            write!(socket,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{response}",response.len()).unwrap();
        }
    });
    let config = Config::default();
    let control = config.control(Cancel::default());
    let provider = OpenAi::new(&endpoint, "fixture-key").unwrap();
    assert_eq!(provider.models(&control).unwrap()[0].name, "test-model");
    let schema = serde_json::json!({"properties":{"action":{"enum":["summary"]}}});
    let messages = [Message::new(Role::User, "Summarize")];
    let response = provider
        .complete(
            &Request {
                model: "test-model",
                messages: &messages,
                tools: &[],
                schema: Some(&schema),
                stream: false,
                context_tokens: config.context_tokens,
                generation_tokens: config.generation_tokens,
            },
            &control,
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(
        tagwise_llm::structured::<serde_json::Value>(&response).unwrap()["action"],
        "summary"
    );
    server.join().unwrap();
}

#[test]
fn rejects_insecure_remote_urls_and_header_injection() {
    assert!(OpenAi::new("http://example.test/v1", "fixture-key").is_err());
    assert!(OpenAi::new("https://example.test/v1?key=fixture", "").is_err());
    assert!(OpenAi::new("https://example.test/v1", "key\r\nother: value").is_err());
}
