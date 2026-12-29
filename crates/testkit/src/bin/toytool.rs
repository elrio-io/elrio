//! A tiny deterministic tool for tests. GNU and BSD coreutils produce
//! different bytes (e.g. `wc` padding), which would break cross-platform
//! golden hashes, so tests use this instead.
//!
//! ```text
//! toytool repeat <in> <times> <out>                      input repeated <times> times
//! toytool case [--delay-ms N] <upper|lower> <in> <out>   writes half, sleeps N ms, writes the rest
//! toytool case --hold-until <path> <upper|lower> <in> <out>
//!                                                         writes half, waits until <path> exists (a
//!                                                         gate a test opens), writes the rest
//! toytool count <in> <out>                               "<lines> <words> <bytes>\n"
//! toytool decide <in> <threshold> <out>                  {"value":"big"|"small"} by input size
//! toytool env <out>                                      sorted environment, one KEY=VALUE per line
//! toytool nondet <out>                                   timestamp, pid and random bits (differs on every call)
//! toytool fail <code>                                    exits with <code>
//! toytool concat <out> <in>...                           concatenates inputs in argument order
//! toytool use [--cpu-ms N] [--memory-mb N] [--scratch-mb N] [--hold-ms N] [--hold-until <path>] <out>
//!                                                         burns N ms of CPU time, then holds N MiB of
//!                                                         memory and an N MiB file in $TMPDIR for
//!                                                         --hold-ms and until <path> exists (a gate a
//!                                                         test opens), deletes the file, writes "ok\n"
//! toytool say [--every-ms N] [--stamp] <stdout|stderr> <line>...
//!                                                         prints each line to the stream, waiting
//!                                                         N ms after each; --stamp prefixes the time
//! toytool spew <stdout|stderr> <bytes>                    exactly <bytes> bytes: "first\n", filler
//!                                                         lines, "last\n"
//! ```

use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("toytool: {e}");
            ExitCode::from(2)
        }
    }
}

type Result<T> = std::result::Result<T, String>;

fn read(path: &str) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|e| format!("read {path}: {e}"))
}

fn write(path: &str, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes).map_err(|e| format!("write {path}: {e}"))
}

fn run(args: &[String]) -> Result<ExitCode> {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["repeat", input, times, out] => {
            let n: usize = times.parse().map_err(|_| format!("bad count {times}"))?;
            write(out, &read(input)?.repeat(n))?;
        }
        ["case", "--delay-ms", ms, mode, input, out] => {
            case(mode, input, out, ms.parse().map_err(|_| "bad delay")?)?
        }
        ["case", "--hold-until", gate, mode, input, out] => {
            case_held(mode, input, out, std::path::Path::new(gate))?
        }
        ["case", mode, input, out] => case(mode, input, out, 0)?,
        ["count", input, out] => {
            let data = read(input)?;
            let text = String::from_utf8_lossy(&data);
            let lines = data.iter().filter(|&&b| b == b'\n').count();
            let words = text.split_ascii_whitespace().count();
            write(out, format!("{lines} {words} {}\n", data.len()).as_bytes())?;
        }
        ["decide", input, threshold, out] => {
            let t: usize = threshold
                .parse()
                .map_err(|_| format!("bad threshold {threshold}"))?;
            let value = if read(input)?.len() > t {
                "big"
            } else {
                "small"
            };
            write(out, format!("{{\"value\":\"{value}\"}}").as_bytes())?;
        }
        ["env", out] => {
            let mut vars: Vec<String> = std::env::vars()
                .map(|(k, v)| format!("{k}={v}\n"))
                .collect();
            vars.sort();
            write(out, vars.concat().as_bytes())?;
        }
        ["nondet", out] => {
            // The clock alone is not enough: two processes woken together
            // can read the same (microsecond-resolution) time.
            use std::hash::{BuildHasher, Hasher};
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let random = std::collections::hash_map::RandomState::new()
                .build_hasher()
                .finish();
            write(
                out,
                format!("{nanos} {} {random:016x}\n", std::process::id()).as_bytes(),
            )?;
        }
        ["concat", out, inputs @ ..] => {
            let mut data = Vec::new();
            for input in inputs {
                data.extend(read(input)?);
            }
            write(out, &data)?;
        }
        ["use", rest @ ..] => use_resources(rest)?,
        ["say", rest @ ..] => say(rest)?,
        ["spew", stream, bytes] => spew(stream, bytes.parse().map_err(|_| "bad size")?)?,
        ["fail", code] => return Ok(ExitCode::from(code.parse::<u8>().map_err(|_| "bad code")?)),
        _ => return Err(format!("unknown arguments {a:?}")),
    }
    Ok(ExitCode::SUCCESS)
}

/// Uses a set amount of CPU, memory and scratch disk, for usage tests.
fn use_resources(args: &[&str]) -> Result<()> {
    let (mut cpu_ms, mut memory_mb, mut scratch_mb, mut hold_ms) = (0u64, 0usize, 0usize, 0u64);
    let mut gate = None;
    let mut rest = args;
    let out = loop {
        match rest {
            ["--hold-until", path, tail @ ..] => {
                gate = Some(std::path::Path::new(*path));
                rest = tail;
            }
            [flag, value, tail @ ..] if flag.starts_with("--") => {
                let n: u64 = value.parse().map_err(|_| format!("bad {flag} {value}"))?;
                let n_usize = usize::try_from(n).map_err(|_| format!("{flag} too big"))?;
                match *flag {
                    "--cpu-ms" => cpu_ms = n,
                    "--memory-mb" => memory_mb = n_usize,
                    "--scratch-mb" => scratch_mb = n_usize,
                    "--hold-ms" => hold_ms = n,
                    _ => return Err(format!("unknown flag {flag}")),
                }
                rest = tail;
            }
            [out] => break *out,
            _ => return Err(format!("unknown arguments {args:?}")),
        }
    };
    // CPU first, on its own, so memory and disk are held only while asleep.
    // Counted in CPU time, not wall-clock time, so a busy machine that gives
    // this process only a share of a CPU still gets the amount asked for.
    let target = Duration::from_millis(cpu_ms);
    let mut x: u64 = 1;
    while cpu_time()? < target {
        for _ in 0..10_000 {
            x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
        }
    }
    // A non-zero fill touches every page, so it is resident, not just reserved.
    let memory = std::hint::black_box(vec![1u8; memory_mb << 20]);
    let tmp = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
    let scratch = std::path::Path::new(&tmp).join("toytool-use.scratch");
    if scratch_mb > 0 {
        let mut f = std::fs::File::create(&scratch).map_err(|e| format!("create scratch: {e}"))?;
        let block = vec![1u8; 1 << 20];
        for _ in 0..scratch_mb {
            f.write_all(&block).map_err(|e| e.to_string())?;
        }
        f.sync_all().map_err(|e| e.to_string())?;
    }
    std::thread::sleep(Duration::from_millis(hold_ms));
    if let Some(gate) = gate {
        wait_for(gate)?;
    }
    if scratch_mb > 0 {
        std::fs::remove_file(&scratch).map_err(|e| format!("remove scratch: {e}"))?;
    }
    drop(memory);
    write(out, b"ok\n")
}

/// Waits until `gate` exists. A test creates it once it has seen what it
/// needed while the step ran; the limit only stops a forgotten gate from
/// leaving the process behind.
fn wait_for(gate: &std::path::Path) -> Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(300);
    while !gate.exists() {
        if std::time::Instant::now() > deadline {
            return Err(format!("{} never opened", gate.display()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

/// This process's CPU time so far.
fn cpu_time() -> Result<Duration> {
    use nix::time::{ClockId, clock_gettime};
    let t =
        clock_gettime(ClockId::CLOCK_PROCESS_CPUTIME_ID).map_err(|e| format!("cpu clock: {e}"))?;
    let secs = u64::try_from(t.tv_sec()).unwrap_or(0);
    let nanos = u32::try_from(t.tv_nsec()).unwrap_or(0);
    Ok(Duration::new(secs, nanos))
}

fn case(mode: &str, input: &str, out: &str, delay_ms: u64) -> Result<()> {
    case_with(mode, input, out, || {
        std::thread::sleep(Duration::from_millis(delay_ms));
        Ok(())
    })
}

/// `case`, held halfway until a test opens `gate`.
fn case_held(mode: &str, input: &str, out: &str, gate: &std::path::Path) -> Result<()> {
    case_with(mode, input, out, || wait_for(gate))
}

/// Writes half of `input` converted, calls `pause`, then writes the rest.
fn case_with(mode: &str, input: &str, out: &str, pause: impl FnOnce() -> Result<()>) -> Result<()> {
    let data = read(input)?;
    let converted = match mode {
        "upper" => data.to_ascii_uppercase(),
        "lower" => data.to_ascii_lowercase(),
        _ => return Err(format!("bad mode {mode}")),
    };
    let (head, tail) = converted.split_at(converted.len() / 2);
    let mut f = std::fs::File::create(out).map_err(|e| format!("create {out}: {e}"))?;
    f.write_all(head)
        .and_then(|()| f.flush())
        .map_err(|e| e.to_string())?;
    pause()?;
    f.write_all(tail).map_err(|e| e.to_string())
}

fn stream(name: &str) -> Result<Box<dyn Write>> {
    match name {
        "stdout" => Ok(Box::new(std::io::stdout())),
        "stderr" => Ok(Box::new(std::io::stderr())),
        _ => Err(format!("bad stream {name}")),
    }
}

/// Prints lines to a stream, for log tests.
fn say(args: &[&str]) -> Result<()> {
    let (mut every_ms, mut stamp) = (0u64, false);
    let mut rest = args;
    loop {
        match rest {
            ["--every-ms", ms, tail @ ..] => {
                every_ms = ms.parse().map_err(|_| format!("bad --every-ms {ms}"))?;
                rest = tail;
            }
            ["--stamp", tail @ ..] => {
                stamp = true;
                rest = tail;
            }
            _ => break,
        }
    }
    let [name, lines @ ..] = rest else {
        return Err(format!("unknown arguments {args:?}"));
    };
    let mut out = stream(name)?;
    for line in lines {
        let text = if stamp {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            format!("{nanos} {line}\n")
        } else {
            format!("{line}\n")
        };
        out.write_all(text.as_bytes())
            .and_then(|()| out.flush())
            .map_err(|e| e.to_string())?;
        std::thread::sleep(Duration::from_millis(every_ms));
    }
    Ok(())
}

/// Writes exactly `bytes` bytes, starting "first\n" and ending "last\n".
fn spew(name: &str, bytes: usize) -> Result<()> {
    const FIRST: &[u8] = b"first\n";
    const LAST: &[u8] = b"last\n";
    let filler = bytes
        .checked_sub(FIRST.len() + LAST.len())
        .ok_or("size below 11 bytes")?;
    let mut out = std::io::BufWriter::with_capacity(1 << 20, stream(name)?);
    let mut line = vec![b'x'; 63];
    line.push(b'\n');
    let write = |out: &mut dyn Write, b: &[u8]| out.write_all(b).map_err(|e| e.to_string());
    write(&mut out, FIRST)?;
    for _ in 0..filler / line.len() {
        write(&mut out, &line)?;
    }
    write(&mut out, &vec![b'y'; filler % line.len()])?;
    write(&mut out, LAST)?;
    out.flush().map_err(|e| e.to_string())
}
