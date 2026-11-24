//! Exercise the real mpris dispatch against isolated players, never the user's bus.
use super::*;
use dbus::arg::Variant;
use dbus::channel::{MatchingReceiver, Sender};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

#[test]
fn seek_offsets_are_signed_microseconds() {
    assert_eq!(seek_offset(MediaCommand::SeekBackward), -10_000_000);
    assert_eq!(seek_offset(MediaCommand::SeekForward), 10_000_000);
}

#[test]
fn worker_preserves_order_and_selection_and_continues_after_errors() {
    let (sender, receiver) = std_mpsc::channel();
    let requests = [
        ("one".to_owned(), MediaCommand::SeekBackward),
        ("two".to_owned(), MediaCommand::SeekForward),
        ("missing".to_owned(), MediaCommand::SeekForward),
        ("one".to_owned(), MediaCommand::TogglePlayPause),
    ];
    for request in &requests {
        sender.send(request.clone()).unwrap();
    }
    drop(sender);
    let mut executed = Vec::new();
    command_loop(&receiver, |id, command| {
        executed.push((id.to_owned(), command));
        if id == "missing" {
            Err("player disappeared".into())
        } else {
            Ok(())
        }
    });
    assert_eq!(executed, requests);
}

struct TestBus {
    daemon: Child,
    address: String,
    _directory: tempfile::TempDir,
}

impl TestBus {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let mut daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .arg(format!(
                "--address=unix:path={}/bus",
                directory.path().display()
            ))
            .stdout(Stdio::piped())
            .spawn()
            .expect("start isolated dbus-daemon");
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        Self {
            daemon,
            address: address.trim().to_owned(),
            _directory: directory,
        }
    }

    fn finder(&self) -> PlayerFinder {
        let connection = dbus::ffidisp::Connection::open_private(&self.address).unwrap();
        connection.register().unwrap();
        let mut finder = PlayerFinder::for_connection(connection);
        finder.set_player_timeout_ms(500);
        finder
    }
}

impl Drop for TestBus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

#[derive(Default)]
struct Calls {
    can_control: bool,
    can_seek: bool,
    error_on: Option<&'static str>,
    commands: Vec<(String, String, Option<i64>)>,
}

struct TestPlayers {
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
    calls: Arc<Mutex<Calls>>,
}

impl TestPlayers {
    fn new(bus: &TestBus, names: &[&str]) -> Self {
        let connection = Connection::new_address(&bus.address).unwrap();
        for name in names {
            connection.request_name(*name, false, true, false).unwrap();
        }
        let calls = Arc::new(Mutex::new(Calls {
            can_control: true,
            can_seek: true,
            ..Calls::default()
        }));
        let state = Arc::clone(&calls);
        connection.start_receive(
            MatchRule::new_method_call(),
            Box::new(move |message, connection| {
                let mut state = state.lock().unwrap();
                let member = message.member().unwrap().to_string();
                let reply = match member.as_str() {
                    "Get" => {
                        let (_, property): (String, String) = message.read2().unwrap();
                        match property.as_str() {
                            "Identity" => message.method_return().append1(Variant("Test player")),
                            "CanControl" if state.error_on != Some("CanControl") => {
                                message.method_return().append1(Variant(state.can_control))
                            }
                            "CanSeek" if state.error_on != Some("CanSeek") => {
                                message.method_return().append1(Variant(state.can_seek))
                            }
                            _ => message.error(
                                &"org.freedesktop.DBus.Error.UnknownProperty".into(),
                                c"unsupported property",
                            ),
                        }
                    }
                    "Introspect" => message.method_return().append1("<node/>"),
                    "Seek" | "Previous" | "PlayPause" | "Next" => {
                        let offset = if member == "Seek" {
                            Some(message.read1::<i64>().unwrap())
                        } else {
                            None
                        };
                        state.commands.push((
                            message.destination().unwrap().to_string(),
                            member,
                            offset,
                        ));
                        if state.error_on == Some("Seek") {
                            message.error(
                                &"org.freedesktop.DBus.Error.NotSupported".into(),
                                c"unsupported command",
                            )
                        } else {
                            message.method_return()
                        }
                    }
                    _ => message.error(
                        &"org.freedesktop.DBus.Error.UnknownMethod".into(),
                        c"unsupported method",
                    ),
                };
                connection.send(reply).unwrap();
                true
            }),
        );
        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            while !stop_worker.load(Ordering::Acquire) {
                connection.process(Duration::from_millis(10)).unwrap();
            }
        });
        Self {
            stop,
            worker: Some(worker),
            calls,
        }
    }
}

impl Drop for TestPlayers {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.worker.take().unwrap().join().unwrap();
    }
}

#[test]
#[ignore = "requires dbus-daemon and permission to create local Unix sockets"]
fn dispatches_to_selected_player_and_handles_unsupported_and_disappearing_players() {
    let bus = TestBus::new();
    let one = "org.mpris.MediaPlayer2.test_one";
    let two = "org.mpris.MediaPlayer2.test_two";
    let players = TestPlayers::new(&bus, &[one, two]);
    let finder = bus.finder();
    let mut model = crate::model::AppModel::new(
        crate::settings::AppSettings::default(),
        MediaSnapshot {
            players: [one, two]
                .into_iter()
                .map(|id| PlayerInfo {
                    id: id.into(),
                    identity: id.into(),
                    now_playing: NowPlayingData::nothing_playing(),
                })
                .collect(),
            ..MediaSnapshot::default()
        },
    );
    model.select_player(two.into());
    for command in [MediaCommand::SeekBackward, MediaCommand::SeekForward] {
        dispatch_command(&finder, model.selected_player.as_deref().unwrap(), command).unwrap();
    }
    model.select_player(one.into());
    for command in [
        MediaCommand::Previous,
        MediaCommand::TogglePlayPause,
        MediaCommand::Next,
    ] {
        dispatch_command(&finder, model.selected_player.as_deref().unwrap(), command).unwrap();
    }
    assert_eq!(
        players.calls.lock().unwrap().commands,
        vec![
            (two.into(), "Seek".into(), Some(-10_000_000)),
            (two.into(), "Seek".into(), Some(10_000_000)),
            (one.into(), "Previous".into(), None),
            (one.into(), "PlayPause".into(), None),
            (one.into(), "Next".into(), None),
        ]
    );
    for (can_control, can_seek) in [(true, false), (false, true), (false, false)] {
        {
            let mut calls = players.calls.lock().unwrap();
            calls.can_control = can_control;
            calls.can_seek = can_seek;
        }
        for command in [MediaCommand::SeekBackward, MediaCommand::SeekForward] {
            dispatch_command(&finder, two, command).unwrap();
        }
        assert_eq!(players.calls.lock().unwrap().commands.len(), 5);
    }
    // A missing/erroring capability must not cause an unchecked Seek.
    players.calls.lock().unwrap().can_control = true;
    players.calls.lock().unwrap().can_seek = true;
    for property in ["CanControl", "CanSeek"] {
        players.calls.lock().unwrap().error_on = Some(property);
        assert!(dispatch_command(&finder, two, MediaCommand::SeekForward).is_err());
        assert_eq!(players.calls.lock().unwrap().commands.len(), 5);
    }
    players.calls.lock().unwrap().error_on = Some("Seek");
    assert!(dispatch_command(&finder, two, MediaCommand::SeekForward).is_err());
    players.calls.lock().unwrap().error_on = None;
    dispatch_command(&finder, two, MediaCommand::SeekForward).unwrap();
    drop(players);
    assert!(
        dispatch_command(&finder, two, MediaCommand::SeekForward)
            .unwrap_err()
            .contains("disappeared")
    );
}
