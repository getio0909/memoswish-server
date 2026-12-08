use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn mock_response() -> String {
    let pcm = vec![0; 48_000];
    serde_json::json!({
        "audio_base64": base64::engine::general_purpose::STANDARD.encode(pcm),
        "alignment": {
            "characters": ["你", "好"],
            "character_start_times_seconds": [0.12, 0.50],
            "character_end_times_seconds": [0.49, 0.85],
        },
    })
    .to_string()
}

async fn mock(
    payload: Option<String>,
    status: &str,
    length: usize,
    content_type: Option<&str>,
    model_id: &'static str,
) -> (ElevenLabs, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let directory = std::env::temp_dir().join(memoswish_core::ids::new_id());
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("secret");
    std::fs::write(&path, "SECRET_SENTINEL\n").unwrap();
    let engine = ElevenLabs::new(ElevenLabsConfig {
        base_url,
        api_key_file: Some(path),
        model_id: model_id.into(),
        voices: BTreeMap::from([("zh".into(), "configured-zh".into())]),
        timeout_secs: 1,
        ..Default::default()
    })
    .unwrap();
    std::fs::remove_dir_all(directory).unwrap();
    let content_type = content_type.map_or_else(String::new, |mime| format!("Content-Type: {mime}\r\n"));
    let header = format!("HTTP/1.1 {status}\r\n{content_type}Content-Length: {length}\r\nConnection: close\r\n\r\n");
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        loop {
            let mut chunk = [0; 4096];
            let count = stream.read(&mut chunk).await.unwrap();
            assert!(count > 0);
            bytes.extend_from_slice(&chunk[..count]);
            let Some(index) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
            let head = std::str::from_utf8(&bytes[..index]).unwrap().to_ascii_lowercase();
            let length =
                head.lines().find_map(|line| line.strip_prefix("content-length: ")).unwrap().parse::<usize>().unwrap();
            if bytes.len() < index + 4 + length {
                continue;
            }
            assert!(
                head.starts_with(
                    "post /v1/text-to-speech/configured-zh/with-timestamps?output_format=pcm_24000 http/1.1"
                )
            );
            assert!(head.lines().any(|line| line == "xi-api-key: secret_sentinel"));
            assert!(head.lines().any(|line| line == "accept: application/json"));
            let body: serde_json::Value = serde_json::from_slice(&bytes[index + 4..]).unwrap();
            assert_eq!(body["model_id"], model_id);
            if model_id == "eleven_multilingual_v2" {
                assert_eq!(body["voice_settings"], serde_json::json!({"speed": 1.0}));
            } else {
                assert!(body.get("voice_settings").is_none());
            }
            assert_eq!(body["language_code"], "zh");
            assert_eq!(body["text"], "你好");
            break;
        }
        if let Some(payload) = payload {
            stream.write_all(header.as_bytes()).await.unwrap();
            stream.write_all(payload.as_bytes()).await.unwrap();
        } else {
            assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
        }
    });
    (engine, server)
}

fn request() -> TtsRequest {
    TtsRequest { text: "你好".into(), language: "zh-Hans".into(), voice: "default".into(), speed: 1.0 }
}

#[tokio::test]
async fn sends_secret_only_in_header_and_maps_native_alignment() {
    let body = mock_response();
    let length = body.len();
    let (engine, server) =
        mock(Some(body), "200 OK", length, Some("application/json; charset=utf-8"), "eleven_v4").await;
    let output = engine.synthesize(&request()).await.unwrap();
    assert_eq!(output.alignment_quality, Some(AlignmentQuality::Native));
    assert_eq!(output.words.first().unwrap().start_ms, 120);
    assert_eq!(output.words.last().unwrap().end_ms, 850);
    assert_eq!(output.duration_ms, 1000);
    assert_eq!(&output.audio[..4], b"RIFF");
    server.await.unwrap();
}

#[tokio::test]
async fn errors_and_debug_do_not_disclose_secret_and_are_bounded() {
    for (body, status, length, expected) in [
        (Some("SECRET_SENTINEL".into()), "500 Error", 15, "synthesis failed"),
        (Some(String::new()), "200 OK", super::super::SPEECH_JSON_BYTES + 1, "size limit"),
        (None, "200 OK", 0, "timed out"),
    ] {
        let (engine, server) = mock(body, status, length, Some("application/json"), "eleven_v4").await;
        let error = engine.synthesize(&request()).await.unwrap_err();
        assert!(error.to_string().contains(expected));
        assert!(!format!("{engine:?} {:?} {error} {error:?}", engine.cfg).contains("SECRET_SENTINEL"));
        server.await.unwrap();
    }
}

#[tokio::test]
async fn timestamps_reject_other_content_types_and_supported_models_keep_speed() {
    let body = mock_response();
    for mime in [None, Some("text/plain"), Some("audio/wav"), Some("application/jsonp")] {
        let (engine, server) = mock(Some(body.clone()), "200 OK", body.len(), mime, "eleven_v4").await;
        assert!(engine.synthesize(&request()).await.unwrap_err().to_string().contains("response content type"));
        server.await.unwrap();
    }
    let (engine, server) =
        mock(Some(body.clone()), "200 OK", body.len(), Some("application/json"), "eleven_multilingual_v2").await;
    assert!(engine.synthesize(&request()).await.is_ok());
    server.await.unwrap();
}

#[test]
fn mismatched_alignment_is_estimated() {
    let out = decode(mock_response().as_bytes(), "再见").unwrap();
    assert_eq!(out.alignment_quality, Some(AlignmentQuality::Estimated));
}
