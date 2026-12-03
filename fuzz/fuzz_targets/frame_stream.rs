//! Arbitrary bytes, pushed in arbitrary chunk sizes: the decoder never panics, never
//! returns a frame outside the limits, and never buffers more than its cap.
#![no_main]

use halite_deploy_proto::frame::MAX_BUFFERED;
use halite_deploy_proto::{AgentMessage, FrameDecoder, MAX_FRAME, decode};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&chunk, bytes)) = data.split_first() else { return };
    let chunk = usize::from(chunk).max(1);
    let mut d = FrameDecoder::new();
    for piece in bytes.chunks(chunk) {
        if d.push(piece).is_err() {
            return;
        }
        assert!(d.buffered() <= MAX_BUFFERED);
        loop {
            match d.next_frame() {
                Ok(Some(p)) => {
                    assert!(!p.is_empty() && p.len() <= MAX_FRAME);
                    let _ = decode::<AgentMessage>(&p);
                }
                Ok(None) => break,
                Err(_) => return,
            }
        }
    }
});
