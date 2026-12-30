//! seconds, sounds, file
use pixelpouch_record::*;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let sounds = Sounds {
        computer: a[2].contains('c'),
        microphone: a[2].contains('m'),
    };
    let o = Options {
        target: Target::Area(pixelpouch_capture::Rect::new(0, 0, 640, 400)),
        cursor: false,
        leave_out: None,
        sounds,
        path: "tmp.part".into(),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let t = std::time::Instant::now();
    let r = Recorder::start(o, move || tx.send(()).unwrap()).unwrap();
    while r.elapsed().is_none() && !r.has_ended() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    println!("began after {:?}", t.elapsed());
    std::thread::sleep(std::time::Duration::from_secs(a[1].parse().unwrap()));
    let t = std::time::Instant::now();
    r.stop();
    rx.recv().unwrap();
    println!("ended after {:?}", t.elapsed());
    match r.finish() {
        Ok(v) => {
            println!("{v:?}");
            std::fs::rename(v.path, &a[3]).unwrap();
        }
        Err(e) => println!("FAILED {e}"),
    }
}
