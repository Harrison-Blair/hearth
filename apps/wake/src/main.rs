//! Listens to the default microphone and answers the wake word with a tone.

use std::error::Error;
use std::path::Path;
use std::process::ExitCode;
use std::thread;

use chrono::Local;
use hearth_wake::microphone::Microphone;
use hearth_wake::tone::Speakers;
use hearth_wake::wake::Detector;

const MODEL: &str = "models/calcifer.onnx";

fn main() -> ExitCode {
    match run() {
        Ok(never) => match never {},
        Err(error) => {
            eprintln!("hearth-wake: {error}");
            ExitCode::FAILURE
        }
    }
}

enum Never {}

/// Nothing here handles Ctrl-C, so it ends the program and the tone at once.
fn run() -> Result<Never, Box<dyn Error>> {
    let mut detector = Detector::load(Path::new(MODEL))?;
    let host = cpal::default_host();
    loop {
        let microphone = Microphone::find(&host)?;
        let sound = microphone.listen()?;
        let name = microphone.name()?;
        println!("Listening with {name}. Say \"calcifer\". Ctrl-C ends it.");
        detector.restart()?;
        loop {
            let piece = sound.next_piece();
            // After an unplug, a sound server goes on with another source, also with the
            // sound of an output. Then the default is another microphone, or there is none.
            if Microphone::find(&host)? != microphone {
                break;
            }
            if detector.hear(&piece?)? {
                println!("{} calcifer", Local::now().format("%H:%M:%S"));
                let speakers = Speakers::find(&host);
                // The program listens while the tone plays.
                thread::spawn(move || {
                    if let Err(error) = speakers.and_then(|speakers| speakers.play()) {
                        eprintln!("hearth-wake: {error}");
                    }
                });
            }
        }
    }
}
