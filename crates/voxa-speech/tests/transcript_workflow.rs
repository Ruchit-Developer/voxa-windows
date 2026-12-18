//! Exercise the real worker executable through the shared core transcript
//! workflow for streaming and batch-only models. The deterministic mock engine
//! needs no microphone, model files or network access.

use std::{process::Command, thread, time::Duration};
use voxa_core::{
    AppCommand, AppEvent, AppState, CommandOutcome, ModelSelection, RecordingState, SessionId,
    TranscriptOutcome, TranscriptWorkflow, lifecycle::Service,
};
use voxa_speech_client::WorkerSupervisor;
use voxa_speech_protocol::{Event, ModelSpec, RecognitionOptions};

const LIMIT: Duration = Duration::from_secs(5);

fn worker_command() -> Command {
    Command::new(env!("CARGO_BIN_EXE_voxa-speech"))
}

fn timeout() -> ! {
    eprintln!("transcript workflow integration test timed out");
    std::process::exit(2);
}

fn start_recording(state: &mut AppState, workflow: &mut TranscriptWorkflow) -> SessionId {
    let CommandOutcome::RecordingStarted(session) = workflow
        .apply_command(state, AppCommand::StartRecording)
        .unwrap()
    else {
        panic!("expected a recording session");
    };
    assert_eq!(
        workflow.accept_event(state, AppEvent::RecordingStarted(session)),
        TranscriptOutcome::Accepted
    );
    session
}

#[test]
fn real_streaming_worker_previews_reach_core_and_final_delivers_once() {
    thread::spawn(|| {
        thread::sleep(Duration::from_secs(20));
        timeout();
    });
    let mut supervisor = WorkerSupervisor::new(worker_command());
    supervisor.start().unwrap();
    let client = supervisor.client().unwrap();
    let ready = client
        .load_model(ModelSpec::ParakeetUnifiedEnglish, None)
        .unwrap()
        .wait_timeout(LIMIT)
        .unwrap();
    assert!(matches!(ready, Event::ModelReady { .. }));

    let mut state = AppState::default();
    let mut workflow = TranscriptWorkflow::new();
    workflow
        .apply_command(&mut state, AppCommand::SetLiveTranscription(true))
        .unwrap();
    let session = start_recording(&mut state, &mut workflow);

    let options = RecognitionOptions {
        live_preview: true,
        ..RecognitionOptions::default()
    };
    let mut audio = client
        .begin_audio(ModelSpec::ParakeetUnifiedEnglish, session.get(), options)
        .unwrap();
    audio.wait_accepted_timeout(LIMIT).unwrap();

    let mut last_preview = String::new();
    for (index, samples) in [[0i16; 160], [1i16; 160], [2i16; 160]]
        .into_iter()
        .enumerate()
    {
        let sequence = audio.send_audio(&samples).unwrap();
        assert_eq!(sequence, index as u32 + 1);
        match audio.recv_timeout(LIMIT).unwrap() {
            Event::AudioAck {
                sequence: acknowledged,
                ..
            } => assert_eq!(acknowledged, sequence),
            other => panic!("expected audio acknowledgement, got {other:?}"),
        }
        match audio.recv_timeout(LIMIT).unwrap() {
            Event::Partial {
                sequence: preview_sequence,
                text,
                ..
            } => {
                assert_eq!(preview_sequence, sequence);
                last_preview = text.clone();
                assert_eq!(
                    workflow.accept_event(
                        &mut state,
                        AppEvent::Partial {
                            session,
                            sequence: preview_sequence as u64,
                            text,
                        }
                    ),
                    TranscriptOutcome::Preview
                );
            }
            other => panic!("expected streaming preview, got {other:?}"),
        }
        assert_eq!(
            workflow.preview().text(),
            Some(format!("mock preview: {} samples", 160 * (index + 1)).as_str())
        );
    }
    assert_eq!(last_preview, "mock preview: 480 samples");

    workflow
        .apply_command(&mut state, AppCommand::StopRecording(session))
        .unwrap();
    assert_eq!(
        workflow.accept_event(&mut state, AppEvent::CaptureFinalized(session)),
        TranscriptOutcome::Accepted
    );
    audio.end_audio().unwrap();
    let final_text = match audio.recv_timeout(LIMIT).unwrap() {
        Event::Final { text, .. } => text,
        other => panic!("expected one final result, got {other:?}"),
    };
    assert_eq!(final_text, "mock transcript: 480 samples");
    assert_ne!(final_text, last_preview);

    let TranscriptOutcome::Deliver(pending) = workflow.accept_event(
        &mut state,
        AppEvent::Completed {
            session,
            text: final_text.clone(),
        },
    ) else {
        panic!("expected one delivery");
    };
    assert_eq!(pending.text(), final_text);
    assert!(workflow.preview().is_empty());
    assert_eq!(state.recording(), RecordingState::Delivering { session });
    assert!(workflow.confirm_delivery(&mut state, session));
    assert_eq!(state.recording(), RecordingState::Idle);
    assert_eq!(
        workflow.accept_event(
            &mut state,
            AppEvent::Completed {
                session,
                text: "duplicate".into(),
            }
        ),
        TranscriptOutcome::Rejected
    );

    let done = supervisor.request_stop().unwrap();
    assert!(done.recv_timeout(LIMIT).is_ok());
}

#[test]
fn real_batch_worker_emits_no_previews_and_delivers_final_once() {
    thread::spawn(|| {
        thread::sleep(Duration::from_secs(20));
        timeout();
    });
    let mut supervisor = WorkerSupervisor::new(worker_command());
    supervisor.start().unwrap();
    let client = supervisor.client().unwrap();
    let ready = client
        .load_model(ModelSpec::WhisperBase, None)
        .unwrap()
        .wait_timeout(LIMIT)
        .unwrap();
    assert!(matches!(
        ready,
        Event::ModelReady {
            model: ModelSpec::WhisperBase,
            ..
        }
    ));

    let mut state = AppState::default();
    let mut workflow = TranscriptWorkflow::new();
    workflow
        .apply_command(
            &mut state,
            AppCommand::SelectModel(ModelSelection::WhisperBase),
        )
        .unwrap();
    workflow
        .apply_command(&mut state, AppCommand::SetLiveTranscription(true))
        .unwrap();
    let session = start_recording(&mut state, &mut workflow);

    let mut audio = client
        .begin_audio(
            ModelSpec::WhisperBase,
            session.get(),
            RecognitionOptions::default(),
        )
        .unwrap();
    audio.wait_accepted_timeout(LIMIT).unwrap();
    for (index, samples) in [[0i16; 320], [1i16; 320]].into_iter().enumerate() {
        let sequence = audio.send_audio(&samples).unwrap();
        assert_eq!(sequence, index as u32 + 1);
        match audio.recv_timeout(LIMIT).unwrap() {
            Event::AudioAck {
                sequence: acknowledged,
                ..
            } => assert_eq!(acknowledged, sequence),
            other => panic!("batch-only model emitted unexpected event {other:?}"),
        }
        assert!(workflow.preview().is_empty());
    }

    workflow
        .apply_command(&mut state, AppCommand::StopRecording(session))
        .unwrap();
    assert_eq!(
        workflow.accept_event(&mut state, AppEvent::CaptureFinalized(session)),
        TranscriptOutcome::Accepted
    );
    audio.end_audio().unwrap();
    let final_text = match audio.recv_timeout(LIMIT).unwrap() {
        Event::Final { text, .. } => text,
        other => panic!("expected one final result without previews, got {other:?}"),
    };
    assert_eq!(final_text, "mock transcript: 640 samples");
    assert!(workflow.preview().is_empty());

    let TranscriptOutcome::Deliver(pending) = workflow.accept_event(
        &mut state,
        AppEvent::Completed {
            session,
            text: final_text.clone(),
        },
    ) else {
        panic!("expected one delivery");
    };
    assert_eq!(pending.text(), final_text);
    assert!(workflow.confirm_delivery(&mut state, session));
    assert_eq!(state.recording(), RecordingState::Idle);
    assert_eq!(
        workflow.accept_event(
            &mut state,
            AppEvent::Completed {
                session,
                text: "duplicate".into(),
            }
        ),
        TranscriptOutcome::Rejected
    );

    let done = supervisor.request_stop().unwrap();
    assert!(done.recv_timeout(LIMIT).is_ok());
}
