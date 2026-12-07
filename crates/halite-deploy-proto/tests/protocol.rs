//! Protocol tests: every message variant round-trips, malformed input is rejected,
//! and framing survives arbitrary splitting.

use std::collections::{BTreeMap, BTreeSet};

use halite_deploy_proto::frame::{HEADER_LEN, MAX_BUFFERED};
use halite_deploy_proto::{
    DataExport, DataRef, Field, FrameDecoder, FrameError, HostMessage, Label, LogLine, Login, MAX_FRAME,
    Outcome, PROTOCOL_VERSION, Pem, ProjectChanges, ProjectDefinition, ProjectName, ServerMessage, Stream,
    Token, Version, VersionLabel, decode, encode, is_compatible,
};
use proptest::prelude::*;
use proptest::strategy::ValueTree;

// ---------- strategies ----------

fn version() -> impl Strategy<Value = Version> {
    (0u16..=9999, 0u16..=9999, 0u16..=9999).prop_map(|(a, b, c)| format!("v{a}.{b}.{c}").parse().unwrap())
}
fn project() -> impl Strategy<Value = ProjectName> {
    "[a-z0-9][a-z0-9-]{0,62}".prop_map(|s| s.parse().unwrap())
}
fn login() -> impl Strategy<Value = Login> {
    "[a-z0-9][a-z0-9-]{0,38}".prop_map(|s| s.parse().unwrap())
}
fn label() -> impl Strategy<Value = Label> {
    "[A-Za-z0-9._@+-]{1,64}".prop_map(|s| s.parse().unwrap())
}
fn version_label() -> impl Strategy<Value = VersionLabel> {
    prop_oneof![
        version().prop_map(VersionLabel::Release),
        "[0-9a-f]{7,12}".prop_map(|sha| VersionLabel::Other(format!("main@{sha}").parse().unwrap())),
    ]
}
fn log_line() -> impl Strategy<Value = LogLine> {
    "[^\r\n]{0,300}".prop_map(|s| LogLine::try_from(s).unwrap())
}
fn pem() -> impl Strategy<Value = Pem> {
    "[A-Za-z0-9+/=]{0,200}".prop_map(|body| {
        format!("-----BEGIN CERTIFICATE-----\n{body}\n-----END CERTIFICATE-----\n").parse().unwrap()
    })
}
fn data_ref() -> impl Strategy<Value = DataRef> {
    "[!-,.-~][!-~]{0,79}".prop_map(|s| s.parse().unwrap())
}

fn token() -> impl Strategy<Value = Token> {
    "[0-9a-f]{64}".prop_map(|hex| format!("hl1_{hex}").parse().unwrap())
}
fn outcome() -> impl Strategy<Value = Outcome> {
    prop_oneof![
        Just(Outcome::Succeeded),
        Just(Outcome::Failed),
        Just(Outcome::Rejected),
        Just(Outcome::Busy),
        Just(Outcome::Broken)
    ]
}

fn server_message() -> impl Strategy<Value = ServerMessage> {
    prop_oneof![
        any::<u16>().prop_map(|protocol| ServerMessage::Welcome { protocol }),
        log_line().prop_map(|reason| ServerMessage::Refused { reason }),
        (any::<u64>(), project(), version(), login(), any::<bool>()).prop_map(
            |(job_id, project, version, by, major)| ServerMessage::Deploy {
                job_id,
                project,
                version,
                by,
                major
            }
        ),
        (any::<u64>(), project(), login()).prop_map(|(job_id, project, by)| ServerMessage::Rollback {
            job_id,
            project,
            by
        }),
        (any::<u64>(), project(), login(), any::<bool>()).prop_map(|(job_id, project, by, unscrubbed)| {
            ServerMessage::ExportData { job_id, project, by, unscrubbed }
        }),
        (any::<u64>(), project(), data_ref(), login()).prop_map(|(job_id, project, reference, by)| {
            ServerMessage::ImportData { job_id, project, reference, by }
        }),
        project().prop_map(|project| ServerMessage::Status { project }),
        (any::<u64>(), project(), login(), any::<bool>(), any::<bool>()).prop_map(
            |(request_id, project, by, name, clear)| {
                let mut changes = ProjectChanges::default();
                if name {
                    changes.display_name = Some(Field::Set("The app".parse().unwrap()));
                }
                if clear {
                    changes.timeout = Some(Field::Clear);
                } else {
                    changes.timeout = Some(Field::Set("45m".parse().unwrap()));
                }
                ServerMessage::ChangeProject { request_id, project, changes, by }
            }
        ),
        Just(ServerMessage::Ping {}),
        (label(), pem(), pem()).prop_map(|(name, certificate, ca)| ServerMessage::Enrolled {
            name,
            certificate,
            ca
        }),
        pem().prop_map(|certificate| ServerMessage::Renewed { certificate }),
    ]
}

fn host_message() -> impl Strategy<Value = HostMessage> {
    prop_oneof![
        (
            label(),
            any::<u16>(),
            prop::collection::vec(project(), 0..8),
            prop::collection::vec(project(), 0..3),
            prop::collection::vec(project(), 0..3)
        )
            .prop_map(|(host_version, protocol, projects, candidates, refresh_data)| {
                HostMessage::Hello {
                    host_version,
                    protocol,
                    projects,
                    candidates,
                    refresh_data,
                    definitions: vec![],
                }
            }),
        (any::<u64>(), any::<u32>())
            .prop_map(|(uptime_s, load_milli)| HostMessage::Heartbeat { uptime_s, load_milli }),
        Just(HostMessage::Pong {}),
        (any::<u64>(), any::<u32>(), prop_oneof![Just(Stream::Stdout), Just(Stream::Stderr)], log_line())
            .prop_map(|(job_id, seq, stream, line)| HostMessage::JobLog { job_id, seq, stream, line }),
        (
            any::<u64>(),
            outcome(),
            proptest::option::of(version_label()),
            proptest::option::of(version_label()),
            any::<u64>(),
            proptest::option::of(log_line()),
            proptest::option::of((data_ref(), any::<bool>()))
        )
            .prop_map(|(job_id, outcome, live, previous, duration_ms, message, export)| {
                let export = export.map(|(reference, scrubbed)| DataExport { reference, scrubbed });
                HostMessage::JobResult { job_id, outcome, live, previous, duration_ms, message, export }
            }),
        (
            project(),
            proptest::option::of(version_label()),
            proptest::option::of(version_label()),
            any::<bool>(),
            prop::collection::btree_map(label(), label(), 0..6)
        )
            .prop_map(|(project, live, previous, healthy, services)| HostMessage::StatusReport {
                project,
                live,
                previous,
                healthy,
                services
            }),
        (project(), log_line()).prop_map(|(project, message)| HostMessage::StatusError { project, message }),
        (token(), pem(), label()).prop_map(|(token, csr, host_version)| HostMessage::Enrol {
            token,
            csr,
            host_version
        }),
        pem().prop_map(|csr| HostMessage::Renew { csr }),
        (any::<u64>(), project()).prop_map(|(request_id, name)| HostMessage::ProjectChanged {
            request_id,
            definition: ProjectDefinition {
                name,
                display_name: None,
                description: None,
                images: vec![],
                timeout: None,
                changed: vec![],
            },
        }),
        (any::<u64>(), log_line())
            .prop_map(|(request_id, reason)| HostMessage::ChangeRefused { request_id, reason }),
        (project(), login(), any::<u64>()).prop_map(|(project, by, at)| HostMessage::ChangesReplaced {
            project,
            replaced: vec![halite_deploy_proto::AppChange {
                setting: halite_deploy_proto::Setting::Timeout,
                by,
                at
            }],
        }),
    ]
}

/// Exhaustive matches: adding a variant without a strategy above fails to compile here.
fn server_variant(m: &ServerMessage) -> &'static str {
    match m {
        ServerMessage::Welcome { .. } => "welcome",
        ServerMessage::Refused { .. } => "refused",
        ServerMessage::Deploy { .. } => "deploy",
        ServerMessage::Rollback { .. } => "rollback",
        ServerMessage::ExportData { .. } => "export_data",
        ServerMessage::ImportData { .. } => "import_data",
        ServerMessage::Status { .. } => "status",
        ServerMessage::ChangeProject { .. } => "change_project",
        ServerMessage::Ping {} => "ping",
        ServerMessage::Enrolled { .. } => "enrolled",
        ServerMessage::Renewed { .. } => "renewed",
    }
}
fn host_variant(m: &HostMessage) -> &'static str {
    match m {
        HostMessage::Hello { .. } => "hello",
        HostMessage::Heartbeat { .. } => "heartbeat",
        HostMessage::Pong {} => "pong",
        HostMessage::JobLog { .. } => "job_log",
        HostMessage::JobResult { .. } => "job_result",
        HostMessage::StatusReport { .. } => "status_report",
        HostMessage::StatusError { .. } => "status_error",
        HostMessage::Enrol { .. } => "enrol",
        HostMessage::Renew { .. } => "renew",
        HostMessage::ProjectChanged { .. } => "project_changed",
        HostMessage::ChangeRefused { .. } => "change_refused",
        HostMessage::ChangesReplaced { .. } => "changes_replaced",
    }
}

fn round_trip<T>(m: &T) -> T
where
    T: serde::Serialize + serde::de::DeserializeOwned,
{
    let frame = encode(m).unwrap();
    let mut d = FrameDecoder::new();
    d.push(&frame).unwrap();
    let payload = d.next_frame().unwrap().unwrap();
    assert_eq!(d.buffered(), 0);
    decode(&payload).unwrap()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn server_messages_round_trip(m in server_message()) {
        prop_assert_eq!(round_trip(&m), m);
    }

    #[test]
    fn host_messages_round_trip(m in host_message()) {
        prop_assert_eq!(round_trip(&m), m);
    }

    /// Any way of splitting a stream of frames into chunks yields the same messages.
    #[test]
    fn framing_survives_any_split(msgs in prop::collection::vec(host_message(), 1..10), cuts in prop::collection::vec(1usize..64, 1..40)) {
        let stream: Vec<u8> = msgs.iter().flat_map(|m| encode(m).unwrap()).collect();
        let mut d = FrameDecoder::new();
        let mut got = Vec::new();
        let (mut pos, mut i) = (0, 0);
        while pos < stream.len() {
            let n = cuts[i % cuts.len()].min(stream.len() - pos);
            d.push(&stream[pos..pos + n]).unwrap();
            pos += n;
            i += 1;
            while let Some(p) = d.next_frame().unwrap() {
                got.push(decode::<HostMessage>(&p).unwrap());
            }
        }
        prop_assert_eq!(got, msgs);
    }

    /// Arbitrary bytes never panic the decoder or the message parser.
    #[test]
    fn arbitrary_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..512)) {
        let _ = decode::<ServerMessage>(&bytes);
        let _ = decode::<HostMessage>(&bytes);
        let mut d = FrameDecoder::new();
        if d.push(&bytes).is_ok() {
            while let Ok(Some(p)) = d.next_frame() {
                let _ = decode::<HostMessage>(&p);
            }
        }
    }
}

#[test]
fn every_variant_is_generated() {
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let mut server = BTreeSet::new();
    let mut host = BTreeSet::new();
    for _ in 0..2000 {
        server.insert(server_variant(&server_message().new_tree(&mut runner).unwrap().current()));
        host.insert(host_variant(&host_message().new_tree(&mut runner).unwrap().current()));
    }
    assert_eq!(server.len(), 11, "{server:?}");
    assert_eq!(host.len(), 12, "{host:?}");
}

// ---------- the wire format ----------

#[test]
fn wire_format_is_tagged_json() {
    let deploy = ServerMessage::Deploy {
        job_id: 42,
        project: "vclubroom".parse().unwrap(),
        version: "v1.2.3".parse().unwrap(),
        by: "mario-f".parse().unwrap(),
        major: false,
    };
    assert_eq!(
        serde_json::to_string(&deploy).unwrap(),
        r#"{"type":"deploy","job_id":42,"project":"vclubroom","version":"v1.2.3","by":"mario-f","major":false}"#
    );
    assert_eq!(serde_json::to_string(&ServerMessage::Ping {}).unwrap(), r#"{"type":"ping"}"#);
    let status = HostMessage::StatusReport {
        project: "vclubroom".parse().unwrap(),
        live: Some("v9.1.1".parse().unwrap()),
        previous: Some("main@abc1234".parse().unwrap()),
        healthy: true,
        services: BTreeMap::from([("backend".parse().unwrap(), "healthy".parse().unwrap())]),
    };
    assert_eq!(
        serde_json::to_string(&status).unwrap(),
        r#"{"type":"status_report","project":"vclubroom","live":"v9.1.1","previous":"main@abc1234","healthy":true,"services":{"backend":"healthy"}}"#
    );
}

// ---------- malformed input ----------

/// The prototypes' malformed commands, sent as raw payloads: none is a valid message.
#[test]
fn prototype_malformed_commands_are_rejected() {
    let long = "x".repeat(65_536);
    for bad in [
        "deploy 1.2.3",
        "deploy v1.2",
        "deploy v1.2.3.4",
        "deploy v12345.0.0",
        "deploy v1.2.3; rm -rf /",
        "deploy  v1.2.3",
        "Deploy v1.2.3",
        "ping ",
        "status\n",
        "rollback\0",
        "deploy v1.2.3\0x",
        "deploy v.1.2",
        "deploy v1..2",
        "deploy v1.2.",
        "deploy v1.2.-3",
        "deploy $(id)",
        "deploy v1.2.3 v4",
        "../../bin/sh",
        long.as_str(),
        "ping",
        "status",
        "rollback",
        "deploy v1.2.3",
    ] {
        assert!(decode::<ServerMessage>(bad.as_bytes()).is_err(), "{:?}", &bad[..bad.len().min(40)]);
    }
}

/// The same bad versions inside an otherwise valid deploy message.
#[test]
fn bad_versions_inside_messages_are_rejected() {
    for v in [
        "1.2.3",
        "v1.2",
        "v1.2.3.4",
        "v12345.0.0",
        "v1.2.3; rm -rf /",
        "v01.2.3",
        "$(id)",
        "main@abc1234",
        "",
    ] {
        let json = format!(
            r#"{{"type":"deploy","job_id":1,"project":"p","version":{},"by":"u","major":false}}"#,
            serde_json::to_string(v).unwrap()
        );
        assert!(decode::<ServerMessage>(json.as_bytes()).is_err(), "{v:?}");
    }
}

#[test]
fn malformed_json_is_rejected() {
    let ok = r#"{"type":"deploy","job_id":1,"project":"p","version":"v1.2.3","by":"u","major":false}"#;
    assert!(decode::<ServerMessage>(ok.as_bytes()).is_ok());
    for bad in [
        // unknown type, unknown field, missing field, wrong field type
        r#"{"type":"shell","cmd":"id"}"#,
        r#"{"type":"deploy","job_id":1,"project":"p","version":"v1.2.3","by":"u","major":false,"script":"/bin/sh"}"#,
        r#"{"type":"deploy","job_id":1,"project":"p","version":"v1.2.3","by":"u"}"#,
        r#"{"type":"deploy","job_id":"1","project":"p","version":"v1.2.3","by":"u","major":false}"#,
        r#"{"type":"deploy","job_id":-1,"project":"p","version":"v1.2.3","by":"u","major":false}"#,
        // invalid values in otherwise valid messages
        r#"{"type":"deploy","job_id":1,"project":"../etc","version":"v1.2.3","by":"u","major":false}"#,
        r#"{"type":"deploy","job_id":1,"project":"p","version":"v1.2.3","by":"Robert'); DROP","major":false}"#,
        r#"{"type":"status","project":""}"#,
        // structure: trailing data, two values, arrays, scalars, empty, no tag, tag case
        r#"{"type":"ping"} {"type":"ping"}"#,
        r#"{"type":"ping"}x"#,
        r#"[{"type":"ping"}]"#,
        r#""ping""#,
        "",
        "{}",
        r#"{"type":"PING"}"#,
        r#"{"type":"ping","type":"ping"}"#,
        r#"{"type":"ping","extra":1}"#,
    ] {
        assert!(decode::<ServerMessage>(bad.as_bytes()).is_err(), "{bad}");
    }
    // invalid UTF-8
    assert!(decode::<ServerMessage>(b"{\"type\":\"status\",\"project\":\"\xff\"}").is_err());
    // host side: a log line with a line break, a refused label
    assert!(
        decode::<HostMessage>(br#"{"type":"job_log","job_id":1,"seq":0,"stream":"stdout","line":"a\nb"}"#)
            .is_err()
    );
    assert!(decode::<HostMessage>(br#"{"type":"heartbeat","uptime_s":1,"load_milli":1.5}"#).is_err());
    // unit-like messages reject extra fields too (Ping and Pong are empty struct variants for this reason)
    assert!(decode::<HostMessage>(br#"{"type":"pong","extra":1}"#).is_err());
    assert!(decode::<HostMessage>(br#"{"type":"pong"}"#).is_ok());
}

#[test]
fn decode_errors_are_bounded() {
    let huge = format!(r#"{{"type":"{}"}}"#, "x".repeat(60_000));
    let err = decode::<ServerMessage>(huge.as_bytes()).unwrap_err();
    assert!(err.to_string().len() < 300, "{}", err.to_string().len());
}

// ---------- framing ----------

#[test]
fn empty_and_oversized_frames_fail_from_the_header() {
    let mut d = FrameDecoder::new();
    d.push(&0u32.to_be_bytes()).unwrap();
    assert_eq!(d.next_frame(), Err(FrameError::Empty));
    assert_eq!(d.next_frame(), Err(FrameError::Empty), "stays failed");
    assert_eq!(d.push(b"more"), Err(FrameError::Empty), "stays failed");

    let mut d = FrameDecoder::new();
    let too_big = u32::try_from(MAX_FRAME + 1).unwrap();
    d.push(&too_big.to_be_bytes()).unwrap();
    assert_eq!(d.next_frame(), Err(FrameError::TooLarge(too_big)), "rejected before any payload arrives");

    let mut d = FrameDecoder::new();
    d.push(&u32::MAX.to_be_bytes()).unwrap();
    assert_eq!(d.next_frame(), Err(FrameError::TooLarge(u32::MAX)));
}

#[test]
fn a_maximum_size_frame_is_accepted() {
    let mut frame = u32::try_from(MAX_FRAME).unwrap().to_be_bytes().to_vec();
    frame.extend(std::iter::repeat_n(b' ', MAX_FRAME));
    let mut d = FrameDecoder::new();
    d.push(&frame).unwrap();
    assert_eq!(d.next_frame().unwrap().unwrap().len(), MAX_FRAME);
}

#[test]
fn partial_frames_wait_for_more_bytes() {
    let frame = encode(&ServerMessage::Ping {}).unwrap();
    let mut d = FrameDecoder::new();
    for (i, b) in frame.iter().enumerate() {
        assert_eq!(d.next_frame(), Ok(None));
        d.push(&[*b]).unwrap();
        assert_eq!(d.buffered(), i + 1);
    }
    assert_eq!(decode::<ServerMessage>(&d.next_frame().unwrap().unwrap()).unwrap(), ServerMessage::Ping {});
    assert_eq!(d.next_frame(), Ok(None));
}

#[test]
fn unconsumed_bytes_are_capped() {
    let mut d = FrameDecoder::new();
    let chunk = vec![0u8; MAX_BUFFERED];
    d.push(&chunk[..MAX_BUFFERED - HEADER_LEN]).unwrap();
    assert_eq!(d.push(&chunk[..=HEADER_LEN]), Err(FrameError::Overflow));
    assert_eq!(d.buffered(), 0, "buffer released after failure");
}

#[test]
fn oversized_messages_are_not_encoded() {
    let lines: Vec<ProjectName> = (0..2000).map(|i| format!("project-{i:0>50}").parse().unwrap()).collect();
    let hello = HostMessage::Hello {
        host_version: "0.1.0".parse().unwrap(),
        protocol: 1,
        projects: lines,
        candidates: vec![],
        refresh_data: vec![],
        definitions: vec![],
    };
    assert!(encode(&hello).is_err());
}

#[test]
fn only_the_current_protocol_is_compatible() {
    assert!(is_compatible(PROTOCOL_VERSION));
    assert!(!is_compatible(0));
    assert!(!is_compatible(PROTOCOL_VERSION + 1));
}

#[test]
fn data_references_are_printable_without_spaces() {
    for ok in ["s3://bucket/vclubroom/2026-12-03.dump", "x", &"a".repeat(1024)] {
        assert!(ok.parse::<DataRef>().is_ok(), "{ok}");
    }
    for bad in ["", "has space", "tab\there", "ünïcode", "--unscrubbed", "-x", &"a".repeat(1025)] {
        assert!(bad.parse::<DataRef>().is_err(), "{bad:?}");
    }
}

#[test]
fn older_messages_without_the_new_fields_still_parse() {
    let hello: HostMessage =
        serde_json::from_str(r#"{"type":"hello","host_version":"0.4.0","protocol":1,"projects":["app"]}"#)
            .unwrap();
    assert!(
        matches!(hello, HostMessage::Hello { refresh_data, definitions, .. } if refresh_data.is_empty() && definitions.is_empty())
    );
    let result: HostMessage = serde_json::from_str(
        r#"{"type":"job_result","job_id":1,"outcome":"succeeded","live":"v1.2.0","previous":null,"duration_ms":5,"message":null}"#,
    )
    .unwrap();
    assert!(matches!(result, HostMessage::JobResult { export: None, .. }));
    let text = serde_json::to_string(&result).unwrap();
    assert!(!text.contains("export"), "left out when absent: {text}");
}

#[test]
fn project_definitions_are_checked_and_leave_out_what_isnt_set() {
    use halite_deploy_proto::{Description, DisplayName, ImageRef, ProjectDefinition};
    for ok in
        ["ghcr.io/ft-unix/vclubroom-backend", "registry.example.net:5000/a/b", "docker.io/library/nginx"]
    {
        assert!(ok.parse::<ImageRef>().is_ok(), "{ok}");
    }
    for bad in
        ["", "nginx", "GHCR.io/a/b", "/a/b", "-a/b", "a/../b", "a/b c", &format!("a/{}", "b".repeat(199))]
    {
        assert!(bad.parse::<ImageRef>().is_err(), "{bad:?}");
    }
    for ok in ["Virtual Clubroom", "Clubroom · QA", &"é".repeat(80)] {
        assert!(ok.parse::<DisplayName>().is_ok(), "{ok}");
    }
    for bad in ["", " padded", "padded ", "two\nlines", "tab\there", &"é".repeat(81)] {
        assert!(bad.parse::<DisplayName>().is_err(), "{bad:?}");
    }
    assert!("First line.\nSecond line.".parse::<Description>().is_ok());
    assert!("bell\u{7}".parse::<Description>().is_err());
    assert!("trailing\n".parse::<Description>().is_err());
    assert!("x".repeat(501).parse::<Description>().is_err());

    let d = ProjectDefinition {
        name: "app".parse().unwrap(),
        display_name: Some("The app".parse().unwrap()),
        description: None,
        images: vec!["ghcr.io/a/app".parse().unwrap()],
        timeout: None,
        changed: vec![],
    };
    let text = serde_json::to_string(&d).unwrap();
    assert!(!text.contains("description"), "{text}");
    assert_eq!(serde_json::from_str::<ProjectDefinition>(&text).unwrap(), d);
    assert!(serde_json::from_str::<ProjectDefinition>(r#"{"name":"app","images":["NOT VALID"]}"#).is_err());
    assert!(
        serde_json::from_str::<ProjectDefinition>(r#"{"name":"app","script":"/x"}"#).is_err(),
        "no scripts"
    );
}

#[test]
fn project_changes_only_carry_the_settings_apps_may_change() {
    use halite_deploy_proto::{JobTimeout, timeout_seconds};
    let changes: ProjectChanges = serde_json::from_str(
        r#"{"display_name":{"set":"The app"},"description":"clear","timeout":{"set":"2h"}}"#,
    )
    .unwrap();
    assert_eq!(changes.description, Some(Field::Clear));
    assert_eq!(serde_json::to_string(&ProjectChanges::default()).unwrap(), "{}");
    for bad in [
        r#"{"script":{"set":"/x"}}"#,
        r#"{"env":{"set":{}}}"#,
        r#"{"timeout":{"set":"25h"}}"#,
        r#"{"timeout":"later"}"#,
    ] {
        assert!(serde_json::from_str::<ProjectChanges>(bad).is_err(), "{bad}");
    }
    assert_eq!(timeout_seconds("90s"), Some(90));
    assert_eq!(timeout_seconds("24h"), Some(86_400));
    for bad in ["", "0m", "05m", "45", "m", "1d", "25h", "1.5h", "999999s"] {
        assert!(bad.parse::<JobTimeout>().is_err(), "{bad:?}");
    }
}

#[test]
fn hellos_from_halite_agent_0_7_are_still_read() {
    let old = r#"{"type":"hello","protocol":1,"agent_version":"0.7.0","projects":[]}"#;
    let HostMessage::Hello { host_version, .. } = serde_json::from_str::<HostMessage>(old).unwrap() else {
        panic!("not a hello")
    };
    assert_eq!(host_version.as_str(), "0.7.0");
}
