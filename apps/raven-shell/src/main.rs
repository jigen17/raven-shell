//! raven-shell — the shell host.
//!
//! v1: hosts the single shell-wide socket (`$XDG_RUNTIME_DIR/raven.sock`)
//! and routes commands. The bar, launcher and picker join this same event
//! loop later.

use calloop::EventLoop;
use raven_ipc::{attach, bind, socket_path, Command, Route};

struct Shell {
    exit: bool,
}

fn main() {
    env_logger::init();

    let path = socket_path("raven.sock");
    let listener = match bind(&path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("raven-shell: couldn't bind {}: {e}", path.display());
            std::process::exit(1);
        }
    };
    log::info!("listening on {}", path.display());

    let mut event_loop: EventLoop<Shell> =
        EventLoop::try_new().expect("couldn't create event loop");
    let handle = event_loop.handle();

    attach(
        &handle,
        listener,
        |shell: &mut Shell, _conn, line| match raven_ipc::parse(line) {
            Command::Quit => {
                shell.exit = true;
                Route::Respond("ok\n".into())
            }
            Command::WallSet { .. }
            | Command::WallNext
            | Command::WallStatus
            | Command::WallQuit => Route::Forward {
                topic: "wall".into(),
                line: line.to_string(),
            },
            Command::Subscribe(_) => {
                Route::Respond("err: malformed sub (usage: sub <topic>)\n".into())
            }
            Command::Unparsed(raw) => {
                Route::Respond(format!("err: unknown command ({raw})\n"))
            }
        },
    )
    .expect("couldn't attach ipc server");

    let mut shell = Shell { exit: false };
    while !shell.exit {
        if let Err(e) = event_loop.dispatch(None, &mut shell) {
            eprintln!("raven-shell: loop error: {e}");
            break;
        }
    }

    let _ = std::fs::remove_file(socket_path("raven.sock"));
    log::info!("shell exiting");
}
