//! Arbitrary text as a version: never panics, and anything accepted prints back to
//! exactly the same text (one spelling per version).
#![no_main]

use halite_deploy_proto::Version;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        if let Ok(v) = s.parse::<Version>() {
            assert_eq!(v.to_string(), s);
        }
    }
});
