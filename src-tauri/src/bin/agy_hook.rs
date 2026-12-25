use std::io::{self, Read, Write};
use std::time::Duration;

use feishu_sync_core::hook_client::{resolve_default_hook_url, run_hook_over_tcp};

fn main() {
    let mut input = String::new();
    let _ = io::stdin().read_to_string(&mut input);
    let url = resolve_default_hook_url();
    let out = run_hook_over_tcp(
        &url,
        &input,
        Duration::from_millis(250),
        Duration::from_secs(3550),
    );
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(out.as_bytes());
    let _ = stdout.write_all(b"\n");
    let _ = stdout.flush();
}
