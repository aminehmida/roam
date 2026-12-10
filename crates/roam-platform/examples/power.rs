//! Prints sleep and wake events, to check the IOKit code by hand:
//!
//!     cargo run -p roam-platform --example power
//!
//! Then put the Mac to sleep (Apple menu → Sleep, or `pmset sleepnow` in
//! another terminal) and wake it. Expected: "will sleep", two seconds
//! later "allowing sleep" from another thread, the machine sleeps, and on
//! wake "did wake". Stop with Ctrl-C.

#[cfg(target_os = "macos")]
fn main() {
    use roam_core::platform::PowerEvent;
    use std::time::{Duration, Instant};

    let start = Instant::now();
    let stamp = move || format!("[{:>7.1}s]", start.elapsed().as_secs_f32());
    println!("{} waiting for sleep and wake events", stamp());
    let result = roam_platform::power::run(Box::new(move |event| match event {
        PowerEvent::WillSleep(ack) => {
            println!("{} will sleep; flushing for 2 s", stamp());
            // The daemon acks from another thread once peers have caught up.
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(2));
                println!("{} allowing sleep", stamp());
                ack.allow();
            });
        }
        PowerEvent::DidWake => println!("{} did wake", stamp()),
    }));
    match result {
        Ok(()) => println!("the run loop stopped"),
        Err(e) => eprintln!("error: {e}"),
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("sleep and wake events are only implemented for macOS");
}
