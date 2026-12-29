//! A real vision model sees a picture sent the way Stick sends one. Runs only
//! where `STICK_REAL_VISION_URL` (an OpenAI-shaped endpoint, such as a local
//! Ollama with a small vision model) is set, as GitHub's real-models job does.

use std::sync::Arc;
use stick_core::env::MapEnv;
use stick_core::{ChatRequest, Config, Message, Provider};
use stick_llm::ProviderChain;

/// A red square on white, 256 pixels across.
const RED_SQUARE: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAQAAAAEACAIAAADTED8xAAAC10lEQVR4nO3VsQ0CQRAEQQ6RCfmHRCz7JtL7rzW6KoJxWnNm5gVV7+0BsEkApAmANAGQJgDSBECaAEgTAGkCIE0ApAmANAGQJgDSBECaAEgTAGkCIE0ApAmANAGQJgDSBECaAEgTAGkCIE0ApAmANAGQJgDSBECaAEgTAGkCIE0ApAmANAGQJgDSBECaAEgTAGkCIE0ApAmANAGQJgDSBECaAEj7bA+4+52zPYFnfWe2J/x5ANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZAmANIEQJoASBMAaQIgTQCkCYA0AZB2ZmZ7A6zxAKQJgDQBkCYA0gRAmgBIEwBpAiBNAKQJgDQBkCYA0gRAmgBIEwBpAiBNAKQJgDQBkCYA0gRAmgBIEwBpAiBNAKQJgDQBkCYA0gRAmgBIEwBpAiBNAKQJgDQBkCYA0gRAmgBIEwBpAiBNAKQJgDQBkCYA0gRAmgBIuwAcFwr7WgQzSAAAAABJRU5ErkJggg==";

#[tokio::test]
async fn a_real_vision_model_sees_the_picture_stick_sends() {
    let Ok(url) = std::env::var("STICK_REAL_VISION_URL") else {
        eprintln!("skipped: no real vision model here");
        return;
    };
    let model = std::env::var("STICK_REAL_VISION_MODEL").unwrap_or_else(|_| "qwen2.5vl:3b".to_string());
    let dir = std::env::temp_dir().join(format!("stick-vision-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let yaml = format!(
        "paths:\n  data: {}\nservices:\n  app_api: true\nproviders:\n  - name: local\n    base_url: {url}\n    api_key_env: \"\"\n    model: {model}\n    keyless: true\n    vision: true\n    timeout: 600\n    first_byte_timeout: 600\n",
        dir.display()
    );
    let cfg = Config::parse_str(&yaml, false, &MapEnv::from_pairs([("X", "y")])).unwrap();
    let chain = ProviderChain::new(
        cfg.providers.clone(),
        cfg.env_overrides.clone(),
        Arc::new(MapEnv::from_pairs([("X", "y")])),
        Arc::new(stick_core::SystemClock),
        None,
    )
    .unwrap();
    let mut ask = Message::user("What colour is the square in this picture? Answer with one word.");
    ask.images.push(RED_SQUARE.to_string());
    let req = ChatRequest { messages: vec![ask], ..Default::default() };
    let resp = chain.chat(&req).await.unwrap();
    println!("the model said: {:?}", resp.content);
    assert!(resp.content.to_lowercase().contains("red"), "{}", resp.content);
}
