//! Whether tests that need the kernel sandbox run, are skipped or fail.

use open_colloquium::adapters::sandbox::supported;
use std::env;

/// Without `OC_REQUIRE_SANDBOX=1`, a test skipped for lack of a sandbox counts as passed.
pub fn sandbox_available() -> bool {
    let required = env::var("OC_REQUIRE_SANDBOX").is_ok_and(|value| value == "1");
    decide(supported(), required)
}

fn decide(supported: anyhow::Result<()>, required: bool) -> bool {
    let Err(error) = supported else {
        return true;
    };
    assert!(!required, "the sandbox is required: {error:#}");
    eprintln!("skipped: {error:#}");
    false
}

#[test]
fn missing_sandbox_skips_unless_required() {
    let missing = || Err(anyhow::anyhow!("no Landlock"));
    assert!(decide(Ok(()), true));
    assert!(!decide(missing(), false));
    assert!(std::panic::catch_unwind(|| decide(missing(), true)).is_err());
}
