//! Line protocol: `verb [args...]` in, `ok…`/`err…` line out.

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// `sub <topic>` — register this connection as the handler for `topic`.
    Subscribe(String),
    /// `wall set <path> [mode] [x y]` — effect mode, origin 0..1 (y up).
    WallSet {
        path: PathBuf,
        mode: Option<u32>,
        origin: Option<[f32; 2]>,
    },
    /// `wall next` — rotate to the next scheduled wallpaper.
    WallNext,
    /// `wall status` — current wallpaper / scheduler state.
    WallStatus,
    /// `wall quit` — stop the wallpaper daemon.
    WallQuit,
    /// `picker [open|close|toggle]` — the shell's wallpaper picker panel.
    Picker(PickerAction),
    /// `media [open|close|toggle]` — the now-playing popup.
    Media(PickerAction),
    /// `launcher [open|close|toggle]` — the app launcher overlay.
    Launcher(PickerAction),
    /// `lock` — engage the session lock (ext-session-lock lock screen).
    Lock,
    /// `unlock` — release the session lock again.
    Unlock,
    /// `polkit-test` — trigger a real polkit request against the shell
    /// itself so the password dialog pops up (debug/testing).
    PolkitTest,
    /// `quit` — stop the shell itself.
    Quit,
    /// Anything else (kept raw so relaying stays lossless).
    Unparsed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PickerAction {
    #[default]
    Toggle,
    Open,
    Close,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Response {
    Ok,
    OkMsg(String),
    Err(String),
}

impl Response {
    /// Wire form, newline included.
    pub fn to_wire(&self) -> String {
        match self {
            Response::Ok => "ok\n".into(),
            Response::OkMsg(m) => format!("ok {m}\n"),
            Response::Err(e) => format!("err: {e}\n"),
        }
    }
}

/// Parse one command line. Unknown input becomes [`Command::Unparsed`].
pub fn parse(line: &str) -> Command {
    let mut it = line.split_whitespace();
    match it.next() {
        Some("sub") => Command::Subscribe(it.next().unwrap_or_default().to_string()),
        Some("wall") => match it.next() {
            Some("set") => {
                let Some(path) = it.next() else {
                    return Command::Unparsed(line.to_string());
                };
                let mode = it.next().and_then(|m| m.parse::<u32>().ok());
                let x = it.next().and_then(|v| v.parse::<f32>().ok());
                let y = it.next().and_then(|v| v.parse::<f32>().ok());
                let origin = match (x, y) {
                    (Some(x), Some(y)) => Some([x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)]),
                    _ => None,
                };
                Command::WallSet {
                    path: PathBuf::from(path),
                    mode,
                    origin,
                }
            }
            Some("next") => Command::WallNext,
            Some("status") => Command::WallStatus,
            Some("quit") => Command::WallQuit,
            _ => Command::Unparsed(line.to_string()),
        },
        Some("picker") => Command::Picker(match it.next() {
            None | Some("toggle") => PickerAction::Toggle,
            Some("open") => PickerAction::Open,
            Some("close") => PickerAction::Close,
            Some(_) => return Command::Unparsed(line.to_string()),
        }),
        Some("media") => Command::Media(match it.next() {
            None | Some("toggle") => PickerAction::Toggle,
            Some("open") => PickerAction::Open,
            Some("close") => PickerAction::Close,
            Some(_) => return Command::Unparsed(line.to_string()),
        }),
        Some("launcher") => Command::Launcher(match it.next() {
            None | Some("toggle") => PickerAction::Toggle,
            Some("open") => PickerAction::Open,
            Some("close") => PickerAction::Close,
            Some(_) => return Command::Unparsed(line.to_string()),
        }),
        Some("lock") => Command::Lock,
        Some("unlock") => Command::Unlock,
        Some("polkit-test") => Command::PolkitTest,
        Some("quit") => Command::Quit,
        _ => Command::Unparsed(line.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_full() {
        assert_eq!(
            parse("wall set /a/b.jpg 3 0.2 0.8"),
            Command::WallSet {
                path: "/a/b.jpg".into(),
                mode: Some(3),
                origin: Some([0.2, 0.8]),
            }
        );
    }

    #[test]
    fn set_path_only() {
        assert_eq!(
            parse("wall set /a/b.jpg"),
            Command::WallSet {
                path: "/a/b.jpg".into(),
                mode: None,
                origin: None,
            }
        );
    }

    #[test]
    fn set_bad_origin_falls_back() {
        let Command::WallSet { origin, mode, .. } = parse("wall set x.jpg 2 nope") else {
            panic!("expected WallSet");
        };
        assert_eq!(mode, Some(2));
        assert_eq!(origin, None);
    }

    #[test]
    fn verbs() {
        assert_eq!(parse("wall next"), Command::WallNext);
        assert_eq!(parse("wall status"), Command::WallStatus);
        assert_eq!(parse("wall quit"), Command::WallQuit);
        assert_eq!(parse("quit"), Command::Quit);
        assert_eq!(parse("sub wall"), Command::Subscribe("wall".into()));
        assert_eq!(parse("bogus"), Command::Unparsed("bogus".into()));
    }

    #[test]
    fn picker_verbs() {
        assert_eq!(parse("picker"), Command::Picker(PickerAction::Toggle));
        assert_eq!(
            parse("picker toggle"),
            Command::Picker(PickerAction::Toggle)
        );
        assert_eq!(parse("picker open"), Command::Picker(PickerAction::Open));
        assert_eq!(parse("picker close"), Command::Picker(PickerAction::Close));
        assert_eq!(
            parse("picker bogus"),
            Command::Unparsed("picker bogus".into())
        );
    }

    #[test]
    fn media_verbs() {
        assert_eq!(parse("media"), Command::Media(PickerAction::Toggle));
        assert_eq!(parse("media toggle"), Command::Media(PickerAction::Toggle));
        assert_eq!(parse("media open"), Command::Media(PickerAction::Open));
        assert_eq!(parse("media close"), Command::Media(PickerAction::Close));
        assert_eq!(
            parse("media bogus"),
            Command::Unparsed("media bogus".into())
        );
    }

    #[test]
    fn launcher_verbs() {
        assert_eq!(parse("launcher"), Command::Launcher(PickerAction::Toggle));
        assert_eq!(
            parse("launcher toggle"),
            Command::Launcher(PickerAction::Toggle)
        );
        assert_eq!(parse("launcher open"), Command::Launcher(PickerAction::Open));
        assert_eq!(
            parse("launcher close"),
            Command::Launcher(PickerAction::Close)
        );
        assert_eq!(
            parse("launcher bogus"),
            Command::Unparsed("launcher bogus".into())
        );
    }

    #[test]
    fn lock_verbs() {
        assert_eq!(parse("lock"), Command::Lock);
        assert_eq!(parse("unlock"), Command::Unlock);
        assert_eq!(parse("polkit-test"), Command::PolkitTest);
    }
}
