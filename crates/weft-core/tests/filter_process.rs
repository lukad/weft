//! Value filters with a real program. The test binary is its own filter: run
//! with `--weft-test-filter` it answers values as a filter program would, so
//! the tests need no interpreter on any system. That needs a main of its own,
//! so this file runs without the test harness.

use std::io::{BufRead, Write};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use weft_core::filter::{Filter, FilterEvent, FilterSpec, StartOptions};
use weft_core::find::{Seek, ValueQuery, find};
use weft_core::value::Bits;
use weft_core::{Format, Label, MapColor, Radix, SignalData, Time, Value, ValueNames};

const CHILD_FLAG: &str = "--weft-test-filter";

fn main() {
    if std::env::args().any(|a| a == CHILD_FLAG) {
        return child();
    }
    let tests: [(&str, fn()); 13] = [
        ("answers_arrive_in_order", answers_arrive_in_order),
        ("a_crash_is_reported_with_stderr", a_crash_is_reported_with_stderr),
        ("a_silent_filter_times_out", a_silent_filter_times_out),
        (
            "a_filter_that_stops_reading_times_out",
            a_filter_that_stops_reading_times_out,
        ),
        (
            "new_requests_do_not_put_off_the_timeout",
            new_requests_do_not_put_off_the_timeout,
        ),
        ("extra_lines_stop_the_filter", extra_lines_stop_the_filter),
        ("a_missing_program_does_not_start", a_missing_program_does_not_start),
        ("dropping_stops_quietly", dropping_stops_quietly),
        ("stopped_programs_are_waited_for", stopped_programs_are_waited_for),
        (
            "what_a_filter_started_stops_with_it",
            what_a_filter_started_stops_with_it,
        ),
        (
            "filters_run_in_their_folder_and_know_the_waveform",
            filters_run_in_their_folder_and_know_the_waveform,
        ),
        ("quitting_stops_every_filter", quitting_stops_every_filter),
        ("value_search_waits_for_names", value_search_waits_for_names),
    ];
    for (name, test) in tests {
        print!("test {name} ... ");
        std::io::stdout().flush().unwrap();
        test();
        println!("ok");
    }
}

/// The filter program: `L` before each value, with a few values that
/// misbehave on purpose. `--pid-file=PATH` has it write its process id
/// there, and `--deaf` has it never read a value. `--start-deaf=PATH`
/// starts a deaf one that writes its id to PATH once a value comes in, as a
/// wrapper script starts the real filter, and keeps the pipes open with it.
fn child() {
    let mut start_deaf = std::env::args().find_map(|a| a.strip_prefix("--start-deaf=").map(str::to_string));
    for arg in std::env::args() {
        if let Some(path) = arg.strip_prefix("--pid-file=") {
            std::fs::write(path, std::process::id().to_string()).unwrap();
        }
    }
    if std::env::args().any(|a| a == "--deaf") {
        loop {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line.unwrap();
        // Only now, as the program may not be in its Windows job before.
        if let Some(pid_file) = start_deaf.take() {
            // Never waited for here: it should go with this program, and
            // the system reaps an orphan.
            #[expect(clippy::zombie_processes)]
            let _deaf = std::process::Command::new(std::env::current_exe().unwrap())
                .args([CHILD_FLAG, "--deaf", &format!("--pid-file={pid_file}")])
                .spawn()
                .unwrap();
        }
        match line.as_str() {
            "0000" => writeln!(out),
            // Where it runs and what it was told.
            "0E1E" => {
                let var = |name| std::env::var(name).unwrap_or_default();
                let dir = std::env::current_dir().unwrap();
                writeln!(
                    out,
                    "{}|{}|{}",
                    dir.display(),
                    var("WEFT_WAVEFORM"),
                    var("PYTHONUNBUFFERED")
                )
            }
            "00FF" => writeln!(out, "?red?bad"),
            "0007" => writeln!(out, "one\ntwo"),
            "DEAD" => loop {
                std::thread::sleep(Duration::from_secs(1));
            },
            "0BAD" => {
                eprintln!("broken value");
                std::process::exit(3);
            }
            v => writeln!(out, "L{v}"),
        }
        .unwrap();
        out.flush().unwrap();
    }
}

fn spec(extra: &[&str]) -> FilterSpec {
    let mut spec = FilterSpec::new(std::env::current_exe().unwrap());
    spec.args = vec![CHILD_FLAG.into()];
    spec.args.extend(extra.iter().map(|a| a.to_string()));
    spec
}

fn start(timeout: Duration) -> (Filter, Receiver<FilterEvent>) {
    start_with(&spec(&[]), timeout)
}

fn start_with(spec: &FilterSpec, timeout: Duration) -> (Filter, Receiver<FilterEvent>) {
    let (tx, rx) = mpsc::channel();
    let options = StartOptions {
        timeout,
        waveform: Some("/sim/run 1/top.fst".into()),
    };
    let filter = Filter::start(spec, &options, move |e| {
        let _ = tx.send(e);
    })
    .unwrap();
    (filter, rx)
}

fn word(value: u128) -> Bits<'static> {
    Bits::Word { width: 16, value }
}

/// Asks for `value` until the filter has an answer, or fails after a while.
fn wait_for(filter: &Filter, rx: &Receiver<FilterEvent>, value: u128) -> Option<Label> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(label) = filter.label(&word(value)) {
            return Some(label);
        }
        assert!(Instant::now() < deadline, "no answer for {value:#x}");
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(FilterEvent::Stopped) => panic!("stopped: {:?}", filter.error()),
            Ok(FilterEvent::Answered) | Err(_) => {}
        }
    }
}

fn wait_stopped(rx: &Receiver<FilterEvent>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(FilterEvent::Stopped) = rx.recv_timeout(Duration::from_millis(100)) {
            return;
        }
    }
    panic!("the filter did not stop");
}

fn answers_arrive_in_order() {
    let (filter, rx) = start(Duration::from_secs(10));
    assert_eq!(filter.label(&word(0x0a05)), None, "asking never waits");
    assert_eq!(&*wait_for(&filter, &rx, 0x0a05).unwrap().text, "L0A05");
    let red = wait_for(&filter, &rx, 0xff).unwrap();
    assert_eq!((&*red.text, red.color), ("bad", Some(MapColor::Red)));

    // Many values at once come back paired with the right ones.
    for v in 0x100..0x600 {
        filter.label(&word(v));
    }
    for v in 0x100..0x600 {
        assert_eq!(*wait_for(&filter, &rx, v).unwrap().text, format!("L{v:04X}"));
    }

    // An empty answer names nothing and is not asked again.
    assert_eq!(filter.label(&word(0)), None);
    assert_eq!(&*wait_for(&filter, &rx, 0x0a06).unwrap().text, "L0A06");
    assert_eq!(filter.label(&word(0)), None);
    // Unknown bits are not sent at all.
    assert_eq!(filter.label(&Bits::from_str_msb("10x1")), None);
    assert_eq!(filter.error(), None);
}

fn a_crash_is_reported_with_stderr() {
    let (filter, rx) = start(Duration::from_secs(10));
    filter.label(&word(0x0bad));
    wait_stopped(&rx);
    let error = filter.error().unwrap();
    assert!(error.contains("exit code 3"), "{error}");
    assert!(error.ends_with(": broken value"), "{error}");
    // A stopped filter asks nothing more and answers what it had.
    assert_eq!(filter.label(&word(1)), None);
}

fn a_silent_filter_times_out() {
    let started = Instant::now();
    let (filter, rx) = start(Duration::from_millis(400));
    filter.label(&word(0xdead));
    wait_stopped(&rx);
    assert!(started.elapsed() >= Duration::from_millis(400));
    let error = filter.error().unwrap();
    assert!(error.starts_with("did not answer within 0.4 s"), "{error}");
    // It never answered, so it may not flush its output.
    assert!(error.contains("flush"), "{error}");
}

fn a_filter_that_stops_reading_times_out() {
    let (filter, rx) = start_with(&spec(&["--deaf"]), Duration::from_millis(400));
    // More than a pipe holds, so writing them blocks.
    for v in 0..40_000 {
        filter.label(&word(v));
    }
    wait_stopped(&rx);
    assert!(filter.error().unwrap().starts_with("did not answer"));
}

fn new_requests_do_not_put_off_the_timeout() {
    let started = Instant::now();
    let (filter, rx) = start(Duration::from_millis(400));
    assert!(wait_for(&filter, &rx, 1).is_some());
    filter.label(&word(0xdead));
    let mut v = 2;
    while filter.error().is_none() {
        assert!(started.elapsed() < Duration::from_secs(5), "the filter was not stopped");
        filter.label(&word(v));
        v += 1;
        std::thread::sleep(Duration::from_millis(50));
    }
    let error = filter.error().unwrap();
    assert!(
        error.starts_with("did not answer") && !error.contains("flush"),
        "{error}"
    );
}

fn extra_lines_stop_the_filter() {
    let (filter, rx) = start(Duration::from_secs(10));
    filter.label(&word(7));
    wait_stopped(&rx);
    assert_eq!(filter.error(), Some("answered more lines than it was asked for"));
}

fn a_missing_program_does_not_start() {
    let missing = FilterSpec::new(std::env::temp_dir().join("weft-no-such-filter"));
    let error = Filter::start(&missing, &StartOptions::default(), |_| {}).unwrap_err();
    assert!(format!("{error:#}").starts_with("could not start"), "{error:#}");
}

fn filters_run_in_their_folder_and_know_the_waveform() {
    let spec = spec(&[]);
    let (filter, rx) = start_with(&spec, Duration::from_secs(10));
    let answer = wait_for(&filter, &rx, 0x0e1e).unwrap();
    let parts: Vec<&str> = answer.text.split('|').collect();
    let real = |p: &std::path::Path| std::fs::canonicalize(p).unwrap();
    assert_eq!(real(parts[0].as_ref()), real(spec.dir().unwrap()));
    assert_eq!(&parts[1..], ["/sim/run 1/top.fst", "1"]);
}

/// Every way a filter stops leaves no zombie process behind.
fn stopped_programs_are_waited_for() {
    let dir = scratch("waited");
    let ways: [(&str, Duration, u128); 3] = [
        ("dropped", Duration::from_secs(10), 1),
        ("timed out", Duration::from_millis(300), 0xdead),
        ("too many lines", Duration::from_secs(10), 7),
    ];
    for (way, timeout, value) in ways {
        let pid_file = dir.join(way.replace(' ', "-"));
        let arg = format!("--pid-file={}", pid_file.display());
        let (filter, rx) = start_with(&spec(&[&arg]), timeout);
        filter.label(&word(value));
        if value == 1 {
            assert!(wait_for(&filter, &rx, 1).is_some());
        } else {
            wait_stopped(&rx);
        }
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        drop(filter);
        wait_gone(pid.trim(), way);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A wrapper's program stops with it, and does not keep the pipes open.
fn what_a_filter_started_stops_with_it() {
    let dir = scratch("tree");
    let pid_file = dir.join("deaf");
    let arg = format!("--start-deaf={}", pid_file.display());
    let (filter, rx) = start_with(&spec(&[&arg]), Duration::from_millis(300));
    filter.label(&word(0xdead));
    wait_stopped(&rx);
    let deadline = Instant::now() + Duration::from_secs(5);
    let pid = loop {
        match std::fs::read_to_string(&pid_file) {
            Ok(pid) if !pid.is_empty() => break pid,
            _ => assert!(Instant::now() < deadline, "the program it started did not run"),
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    drop(filter);
    wait_gone(pid.trim(), "started by the filter");
    std::fs::remove_dir_all(dir).unwrap();
}

fn quitting_stops_every_filter() {
    // On Windows the filters' jobs end with Weft by themselves.
    if cfg!(windows) {
        return;
    }
    let dir = scratch("quit");
    let pid_file = dir.join("pid");
    let arg = format!("--pid-file={}", pid_file.display());
    let (filter, rx) = start_with(&spec(&[&arg]), Duration::from_secs(10));
    filter.label(&word(1));
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(FilterEvent::Answered));
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    // The filter is still held, as the document holds it when Weft quits.
    weft_core::filter::stop_all_programs();
    wait_gone(pid.trim(), "the filter");
    drop(filter);
    std::fs::remove_dir_all(dir).unwrap();
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("weft-filter-test-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Waits for process `pid` to be gone, zombies included.
fn wait_gone(pid: &str, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while process_exists(pid) {
        assert!(Instant::now() < deadline, "{what}: process {pid} is still there");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn process_exists(pid: &str) -> bool {
    let (program, args) = if cfg!(windows) {
        (
            "tasklist",
            vec!["/NH".to_string(), "/FI".into(), format!("PID eq {pid}")],
        )
    } else {
        ("ps", vec!["-o".into(), "stat=".into(), "-p".into(), pid.to_string()])
    };
    let out = std::process::Command::new(program).args(args).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    if cfg!(windows) {
        text.split_whitespace().any(|w| w == pid)
    } else {
        !text.trim().is_empty()
    }
}

fn dropping_stops_quietly() {
    let (filter, rx) = start(Duration::from_secs(10));
    assert!(wait_for(&filter, &rx, 1).is_some());
    drop(filter);
    assert!(
        !matches!(rx.recv_timeout(Duration::from_millis(500)), Ok(FilterEvent::Stopped)),
        "closing is not reported as a failure"
    );
}

/// Words 16 bits wide, changing at the given times.
struct Words(Vec<(Time, u128)>);

impl SignalData for Words {
    fn change_count(&self) -> usize {
        self.0.len()
    }
    fn time_at(&self, k: usize) -> Time {
        self.0[k].0
    }
    fn value(&self, k: usize) -> Value<'_> {
        Value::Bits(word(self.0[k].1))
    }
}

/// A value search on a filtered row waits for the names it needs, and asks
/// for many of them at once.
fn value_search_waits_for_names() {
    let (filter, _rx) = start(Duration::from_secs(10));
    let names = Some(ValueNames::Filter(Arc::new(filter)));
    let seek = |text: &str| {
        let q = ValueQuery::new(text, Format::new(Radix::Hex), None, names.clone(), None).unwrap();
        Seek::Value(Box::new(q))
    };
    let cancel = AtomicBool::new(false);
    let go = |signal: &Words, text: &str, from: Time, forward: bool| {
        find(signal, &seek(text), from, forward, &cancel).unwrap()
    };
    let s = Words(vec![(0, 0x11), (10, 0x12), (20, 0x13), (30, 0x12), (40, 0)]);
    assert_eq!(go(&s, "L0012", 0, true), Some(10));
    assert_eq!(go(&s, "l0012", 10, true), Some(30));
    assert_eq!(go(&s, "L0012", 30, false), Some(10));
    assert_eq!(go(&s, "L0099", 0, true), None);
    // The filter names nothing for 0, so it goes by its number.
    assert_eq!(go(&s, "0", 0, true), Some(40));

    // Thousands of values the filter has not seen, the match at the end.
    let s = Words((0..5000).map(|v| (v as Time * 10, 0x1000 + v)).collect());
    let started = Instant::now();
    assert_eq!(go(&s, "L2387", 0, true), Some(49_990));
    assert_eq!(go(&s, "L1000", 49_990, false), Some(0));
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
}
