//! Against a PulseAudio of its own, without sound cards.

use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread::sleep,
};

use super::*;
use crate::store::tests::directory;

static GO: AtomicBool = AtomicBool::new(false);

struct Server {
    child: Child,
    socket: PathBuf,
    home: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.signal("CONT");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    /// A microphone that hears a tone, and a sink nobody hears.
    fn start(modules: &[&str]) -> Self {
        let home = directory();
        std::fs::create_dir_all(&home).unwrap();
        let socket = home.join("socket");
        let mut command = Command::new("pulseaudio");
        command
            .args([
                "-n",
                "--daemonize=no",
                "--exit-idle-time=-1",
                "--disallow-exit",
                "--use-pid-file=no",
            ])
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &home)
            .env("PULSE_RUNTIME_PATH", &home)
            .env("PULSE_STATE_PATH", &home)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .arg(format!(
                "--load=module-native-protocol-unix auth-anonymous=1 socket={}",
                socket.display()
            ));
        for module in modules {
            command.arg(format!("--load={module}"));
        }
        let child = command.spawn().expect("pulseaudio");
        for _ in 0..200 {
            if socket.exists() {
                break;
            }
            sleep(Duration::from_millis(20));
        }
        sleep(Duration::from_millis(300));
        Self {
            child,
            socket,
            home,
        }
    }

    fn pulse(&self) -> Pulse {
        Pulse {
            server: Some(format!("unix:{}", self.socket.display())),
        }
    }

    fn signal(&self, signal: &str) {
        let _ = Command::new("kill")
            .args([&format!("-{signal}"), &self.child.id().to_string()])
            .status();
    }

    fn pactl(&self, arguments: &[&str]) -> String {
        let output = Command::new("pactl")
            .env("HOME", &self.home)
            .env("XDG_RUNTIME_DIR", &self.home)
            .arg("--server")
            .arg(format!("unix:{}", self.socket.display()))
            .args(arguments)
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn recording(&self) -> bool {
        !self
            .pactl(&["list", "short", "source-outputs"])
            .trim()
            .is_empty()
    }
}

const MICROPHONE: &str = "module-sine-source source_name=mic rate=44100 frequency=400";
const SINK: &str = "module-null-sink sink_name=out";

fn watch() -> Server {
    let server = Server::start(&[SINK, MICROPHONE]);
    server.pactl(&["set-default-source", "mic"]);
    server.pactl(&["set-default-sink", "out"]);
    server
}

fn take(recording: &mut Recording, bytes: usize) -> Vec<u8> {
    let mut sound = Vec::new();
    let end = Instant::now() + Duration::from_secs(5);
    while sound.len() < bytes && Instant::now() < end {
        match recording.sound.try_recv() {
            Ok(piece) => sound.extend(piece),
            Err(mpsc::error::TryRecvError::Empty) => sleep(Duration::from_millis(5)),
            Err(mpsc::error::TryRecvError::Disconnected) => break,
        }
    }
    sound
}

fn ended(recording: &mut Recording, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        match recording.sound.try_recv() {
            Err(mpsc::error::TryRecvError::Disconnected) => return true,
            Err(mpsc::error::TryRecvError::Empty) => sleep(Duration::from_millis(5)),
            Ok(_) => {}
        }
    }
    false
}

#[test]
fn it_records_sixteen_kilohertz_in_small_pieces_until_it_is_dropped() {
    let server = watch();
    for _ in 0..3 {
        let mut recording = server.pulse().start().unwrap();
        let sound = take(&mut recording, audio::BYTES_PER_SECOND);
        assert!(sound.len() >= audio::BYTES_PER_SECOND);
        let samples: Vec<i16> = sound
            .chunks_exact(2)
            .map(|two| i16::from_le_bytes([two[0], two[1]]))
            .collect();
        // The tone is 400 Hz: so many times through zero in a second.
        let second = &samples[samples.len() - audio::RATE as usize..];
        let crossings = second
            .windows(2)
            .filter(|two| (two[0] < 0) != (two[1] < 0))
            .count();
        assert!((760..=840).contains(&crossings), "{crossings}");
        assert!(server.recording());
        let before = Instant::now();
        drop(recording);
        while server.recording() {
            assert!(
                before.elapsed() < Duration::from_millis(500),
                "the microphone is still open"
            );
        }
    }
}

#[test]
fn a_monitor_is_no_microphone() {
    let server = Server::start(&[SINK]);
    assert!(!server.pulse().muted());
    assert!(
        server
            .pactl(&["list", "short", "sources"])
            .contains("out.monitor")
    );
    let mut recording = server.pulse().start().unwrap();
    assert!(ended(&mut recording, Duration::from_secs(2)));
}

#[test]
fn no_server_ends_the_recording() {
    let pulse = Pulse {
        server: Some("unix:/nonexistent/socket".into()),
    };
    let mut recording = pulse.start().unwrap();
    assert!(ended(&mut recording, Duration::from_secs(2)));
    assert!(pulse.muted());
    assert!(pulse.open(44_100, 1, &GO).is_err());
}

#[test]
fn a_server_that_goes_ends_the_recording_and_the_next_one_works() {
    let mut server = watch();
    let mut recording = server.pulse().start().unwrap();
    assert!(!take(&mut recording, 3200).is_empty());
    server.child.kill().unwrap();
    assert!(ended(&mut recording, Duration::from_secs(2)));
    drop(server);
    let server = watch();
    let mut recording = server.pulse().start().unwrap();
    assert!(!take(&mut recording, 3200).is_empty());
}

#[test]
fn a_server_that_hangs_holds_up_nothing() {
    let server = watch();
    let mut recording = server.pulse().start().unwrap();
    assert!(!take(&mut recording, 3200).is_empty());
    server.signal("STOP");
    let before = Instant::now();
    assert!(server.pulse().muted());
    assert!(before.elapsed() < Duration::from_secs(1));
    let stop = Arc::new(AtomicBool::new(false));
    let (pulse, stopped) = (server.pulse(), stop.clone());
    let opening = std::thread::spawn(move || pulse.open(44_100, 1, &stopped).is_err());
    sleep(Duration::from_millis(200));
    stop.store(true, Ordering::SeqCst);
    let before = Instant::now();
    assert!(opening.join().unwrap());
    assert!(before.elapsed() < Duration::from_millis(300));
    let stop = {
        let Recording { sound, guard } = recording;
        drop(guard);
        sound
    };
    let mut left = Recording {
        sound: stop,
        guard: Box::new(()),
    };
    assert!(ended(&mut left, Duration::from_millis(500)));
    server.signal("CONT");
    let before = Instant::now();
    while server.recording() {
        assert!(before.elapsed() < Duration::from_secs(1));
    }
}

#[test]
fn it_plays_to_the_end() {
    let server = watch();
    let mut sink = server.pulse().open(44_100, 1, &GO).unwrap();
    let before = Instant::now();
    sink.write(&vec![1000; 44_100], &GO).unwrap();
    assert!(
        !server
            .pactl(&["list", "short", "sink-inputs"])
            .trim()
            .is_empty()
    );
    sink.drain(&GO).unwrap();
    let took = before.elapsed();
    assert!(
        (Duration::from_millis(850)..Duration::from_secs(3)).contains(&took),
        "{took:?}"
    );
    // Shorter than what it waits for before it starts.
    let mut sink = server.pulse().open(44_100, 2, &GO).unwrap();
    let before = Instant::now();
    sink.write(&vec![1000; 2 * 13_230], &GO).unwrap();
    sink.drain(&GO).unwrap();
    assert!(before.elapsed() > Duration::from_millis(250));
}

#[test]
fn a_stop_ends_the_writing_and_the_draining() {
    let server = watch();
    let pulse = server.pulse();
    for draining in [false, true] {
        let stop = Arc::new(AtomicBool::new(false));
        let (pulse, stopped) = (pulse.clone(), stop.clone());
        let playing = std::thread::spawn(move || {
            let mut sink = pulse.open(44_100, 1, &stopped).unwrap();
            let seconds = if draining { 1 } else { 20 };
            sink.write(&vec![1000; 44_100 * seconds], &stopped).unwrap();
            sink.drain(&stopped).unwrap();
        });
        sleep(Duration::from_millis(400));
        let before = Instant::now();
        stop.store(true, Ordering::SeqCst);
        playing.join().unwrap();
        assert!(before.elapsed() < Duration::from_millis(300));
        assert!(
            server
                .pactl(&["list", "short", "sink-inputs"])
                .trim()
                .is_empty()
        );
    }
}

#[test]
fn muted_is_the_sink_muted_or_at_nothing() {
    let server = watch();
    let pulse = server.pulse();
    assert!(!pulse.muted());
    server.pactl(&["set-sink-mute", "out", "1"]);
    assert!(pulse.muted());
    server.pactl(&["set-sink-mute", "out", "0"]);
    assert!(!pulse.muted());
    server.pactl(&["set-sink-volume", "out", "0"]);
    assert!(pulse.muted());
    server.pactl(&["set-sink-volume", "out", "100%"]);
    assert!(!pulse.muted());
}

#[test]
fn a_source_that_goes_ends_the_recording_and_nothing_else_is_recorded() {
    let server = watch();
    let mut recording = server.pulse().start().unwrap();
    assert!(!take(&mut recording, 3200).is_empty());
    server.pactl(&["unload-module", "module-sine-source"]);
    assert!(ended(&mut recording, Duration::from_secs(2)));
    assert!(!server.recording());
}

#[test]
fn nobody_to_hear_it_is_muted() {
    let server = Server::start(&["module-always-sink"]);
    assert!(server.pactl(&["list", "short", "sinks"]).contains(NOBODY));
    assert!(server.pulse().muted());
}
