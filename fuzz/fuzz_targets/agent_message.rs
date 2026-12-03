//! Arbitrary payloads as a AgentMessage: never panics, and anything accepted re-encodes to a
//! payload that decodes to the same message.
#![no_main]

use halite_deploy_proto::{AgentMessage, decode, encode};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(m) = decode::<AgentMessage>(data) {
        let frame = encode(&m).expect("an accepted message re-encodes");
        let again: AgentMessage = decode(&frame[4..]).expect("a re-encoded message decodes");
        assert_eq!(again, m);
    }
});
