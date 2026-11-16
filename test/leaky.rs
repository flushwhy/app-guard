// Synthetic leaky app for app-guard tests.
// Usage: leaky [MB_PER_TICK] [MILLISECONDS_PER_TICK]
// It commits and touches memory forever; app-guard should detect the growth.
use std::env;
use std::thread;
use std::time::Duration;

fn main() {
    let mb: usize = env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);
    let ms: u64 = env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(400);

    println!("leaky app: {mb} MB every {ms} ms");
    let mut blocks: Vec<Vec<u8>> = Vec::new();
    loop {
        let mut block = vec![0xA5; mb * 1024 * 1024];
        block[0] ^= 1; // make sure the pages are really committed
        blocks.push(block);
        thread::sleep(Duration::from_millis(ms));
    }
}
