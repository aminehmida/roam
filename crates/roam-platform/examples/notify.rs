//! Try notifications on this Mac with the real platform code:
//!
//!   cargo run -p roam-platform --example notify -- setup
//!   cargo run -p roam-platform --example notify -- post "title" "body"

use roam_core::Layout;

fn main() {
    let home = std::env::var_os("HOME").expect("HOME");
    let platform = roam_platform::current(&Layout::under(std::path::Path::new(&home)));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["setup"] => platform
            .setup_notifications()
            .map(|note| println!("{}", note.unwrap_or_else(|| "ready".into()))),
        ["post", title, body] => platform.notify(title, body),
        _ => {
            eprintln!("usage: notify setup | notify post <title> <body>");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
