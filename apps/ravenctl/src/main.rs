//! ravenctl — CLI for the shell socket.
//!
//! Usage:
//!   ravenctl wall set <path> [mode] [x y]   effect 0..19, origin 0..1 (y up)
//!   ravenctl wall next | wall status | wall quit
//!   ravenctl picker [open|close|toggle]
//!   ravenctl quit
//!
//! Paths can't contain spaces (arguments are joined with spaces).

const USAGE: &str = "\
ravenctl — control the raven shell

usage:
  ravenctl wall set <path> [mode] [x y]   set wallpaper (effect 0..19, origin 0..1)
  ravenctl wall next                      rotate wallpaper
  ravenctl wall status                    show current wallpaper
  ravenctl wall quit                      stop the wallpaper daemon
  ravenctl picker [open|close|toggle]     wallpaper picker panel
  ravenctl quit                           stop the shell
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.is_empty() || args[0] == "help" || args[0] == "--help" {
        print!("{USAGE}");
        std::process::exit(if args.is_empty() { 2 } else { 0 });
    }

    let line = args.join(" ");
    match raven_ipc::send(&raven_ipc::socket_path("raven.sock"), &line) {
        Ok(reply) => {
            print!("{reply}");
            if reply.starts_with("err") {
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("ravenctl: {e} (is raven-shell running?)");
            std::process::exit(1);
        }
    }
}
