use voxa_speech_protocol::*;

#[test]
fn reject_reserved_ids_in_both_directions() {
    assert!(decode_command(br#"{"type":"cancel","request_id":0}"#).is_err());
    assert!(decode_event(br#"{"type":"cancelled","request_id":0}"#).is_err());
}

#[test]
fn malformed_peer_input_is_absent_from_diagnostics() {
    for bytes in [
        r#"{"type":"private-marker"}"#,
        r#"{"type":"partial","request_id":"private-marker","sequence":1,"text":"unused"}"#,
        r#"{"type":"cancelled","request_id":1,"private-marker":1}"#,
    ] {
        let error = decode_event(bytes.as_bytes()).unwrap_err();
        assert!(!format!("{error} {error:?}").contains("private-marker"));
    }
}

#[test]
fn invalid_ready_format_cannot_start_audio() {
    let ready = br#"{"type":"model_ready","request_id":5,"model":{"kind":"whisper_base"},"audio":{"channels":2,"bits_per_sample":16,"sample_rate_hz":16000,"encoding":"pcm_s16le"}}"#;
    assert!(decode_event(ready).is_err());
}
