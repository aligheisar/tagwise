use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
    time::Duration,
};
use tagwise_llm::{Cancel, Config, Error, Message, Ollama, Provider, Request, Role};

#[test]
fn parses_bounded_stream_and_rejects_truncation() {
    for done in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let provider = Ollama::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = [0; 4096];
            let _ = socket.read(&mut request).unwrap();
            let body = format!(
                "{{\"message\":{{\"content\":\"hi\"}},\"done\":false}}\n{{\"done\":{done}}}\n"
            );
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(headers.as_bytes()).unwrap();
            socket.write_all(body.as_bytes()).unwrap();
        });
        let config = Config::default();
        let messages = [Message::new(Role::User, "hi")];
        let request = Request {
            model: "test:latest",
            messages: &messages,
            tools: &[],
            schema: None,
            stream: true,
            context_tokens: 8192,
            generation_tokens: 128,
        };
        let mut output = String::new();
        let result = provider.complete(&request, &config.control(Cancel::default()), &mut |text| {
            output.push_str(text)
        });
        server.join().unwrap();
        assert_eq!(output, "hi");
        assert_eq!(result.is_ok(), done);
    }
}

#[test]
fn checks_limits_and_local_endpoint() {
    assert!(Ollama::new("http://192.0.2.1:11434").is_err());
    assert!(Ollama::new("http://localhost:11434/redirect").is_err());
    let messages = [Message::new(Role::User, "x".repeat(9000))];
    let request = Request {
        model: "test",
        messages: &messages,
        tools: &[],
        schema: None,
        stream: false,
        context_tokens: 2048,
        generation_tokens: 512,
    };
    assert!(matches!(request.check_budget(), Err(Error::Limit)));
}

#[test]
#[ignore = "requires a running local Ollama daemon and an installed model"]
fn local_ollama_smoke() {
    let model = std::env::var("TAGWISE_OLLAMA_MODEL")
        .expect("set TAGWISE_OLLAMA_MODEL to an installed model name");
    let endpoint =
        std::env::var("TAGWISE_OLLAMA_ENDPOINT").unwrap_or_else(|_| Config::default().endpoint);
    let provider = Ollama::new(&endpoint).unwrap();
    let control = Config::default().control(Cancel::default());
    assert!(!provider.test(&control).unwrap().is_empty());
    assert!(
        provider
            .models(&control)
            .unwrap()
            .iter()
            .any(|entry| entry.name == model)
    );
    let _ = provider.capabilities(&model, &control).unwrap();
    let schema = serde_json::json!({"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"]});
    let messages = [Message::new(
        Role::User,
        "Return an object with ok set to true.",
    )];
    let response = provider
        .complete(
            &Request {
                model: &model,
                messages: &messages,
                tools: &[],
                schema: Some(&schema),
                stream: false,
                context_tokens: 8192,
                generation_tokens: 512,
            },
            &control,
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(
        tagwise_llm::structured::<serde_json::Value>(&response).unwrap()["ok"],
        true
    );
}
