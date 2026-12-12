//! `bb mem`, `bb batch`, `bb eyectl` — merged from the chhmuonh toolset (v1.6).
//!
//! bb mem: per-agent memory notes with flock-style safety.
//!   bb mem add AGENT TEXT | read AGENT [N] | status AGENT | compact AGENT [KEEP]
//!
//! bb batch: run a file of shell tasks (one command per line, # comments).
//!   bb batch FILE [--fail-fast] [--allow-write]
//!
//! bb eyectl: synthetic keyboard/pointer via /dev/uinput (chhmuonh eyectl).
//!   bb eyectl click X Y | type TEXT | key NAME   (needs /dev/uinput + 1920x1080)

use crate::util;
use std::path::PathBuf;

// ---------------- mem ----------------

fn mem_dir() -> PathBuf {
    util::env_dir("BB_MEM_DIR", "~/.chhmounh/mem")
}

fn mem_path(agent: &str) -> Result<PathBuf, String> {
    if agent.is_empty() || !agent.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err("bad agent name".to_string());
    }
    Ok(mem_dir().join(format!("{}.log", agent)))
}

pub fn mem(args: &[String]) {
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("");
    match cmd {
        "add" => {
            let agent = args.get(1).cloned().unwrap_or_default();
            let text = args[2..].join(" ");
            if text.is_empty() {
                eprintln!("usage: bb mem add AGENT TEXT");
                std::process::exit(2);
            }
            let path = mem_path(&agent).unwrap_or_else(|e| die(e));
            util::append_line(&path, &format!("[{}] {}", util::iso_now(), text)).unwrap_or_else(|e| die(e));
            println!("noted {} ({} lines)", path.display(), count_lines(&path));
        }
        "read" => {
            let agent = args.get(1).cloned().unwrap_or_default();
            let n: usize = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(20);
            let path = mem_path(&agent).unwrap_or_else(|e| die(e));
            let raw = std::fs::read_to_string(&path).unwrap_or_default();
            let lines: Vec<&str> = raw.lines().collect();
            let start = lines.len().saturating_sub(n);
            for line in &lines[start..] {
                println!("{}", line);
            }
            if lines.is_empty() {
                println!("(no memory for {})", agent);
            }
        }
        "status" => {
            let agent = args.get(1).cloned().unwrap_or_default();
            let path = mem_path(&agent).unwrap_or_else(|e| die(e));
            let raw = std::fs::read_to_string(&path).unwrap_or_default();
            let lines: Vec<&str> = raw.lines().collect();
            println!(
                "{}: {} lines, last: {}",
                agent,
                lines.len(),
                lines.last().cloned().unwrap_or("(empty)")
            );
        }
        "compact" => {
            let agent = args.get(1).cloned().unwrap_or_default();
            let keep: usize = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(50);
            let path = mem_path(&agent).unwrap_or_else(|e| die(e));
            let raw = std::fs::read_to_string(&path).unwrap_or_default();
            let lines: Vec<&str> = raw.lines().collect();
            if lines.len() <= keep {
                println!("nothing to compact ({} lines)", lines.len());
                return;
            }
            let dropped = lines.len() - keep;
            let bak = path.with_extension("log.bak");
            std::fs::copy(&path, &bak).ok();
            let kept = lines[dropped..].join("\n") + "\n";
            util::atomic_write(&path, &kept).unwrap_or_else(|e| die(e.to_string()));
            println!("compacted {}: dropped {} lines, backup {}", path.display(), dropped, bak.display());
        }
        "--selftest" => mem_selftest(),
        _ => {
            eprintln!("usage: chh mem add AGENT TEXT | read AGENT [N] | status AGENT | compact AGENT [KEEP]");
            std::process::exit(2);
        }
    }
}

fn count_lines(path: &PathBuf) -> usize {
    std::fs::read_to_string(path).map(|s| s.lines().count()).unwrap_or(0)
}

fn mem_selftest() {
    let dir = std::env::temp_dir().join(format!("bb-mem-selftest-{}", std::process::id()));
    std::env::set_var("BB_MEM_DIR", &dir);
    mem(&["add".into(), "agent1".into(), "first note".into()]);
    mem(&["add".into(), "agent1".into(), "second note".into()]);
    let path = mem_path("agent1").unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("first note") && raw.contains("second note"));
    let _ = std::fs::remove_dir_all(&dir);
    println!("mem selftest ok");
}

// ---------------- batch ----------------

pub fn batch(args: &[String]) {
    let mut file: Option<String> = None;
    let mut fail_fast = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--fail-fast" => { fail_fast = true; i += 1; }
            "--allow-write" => { i += 1; } // informational: commands decide what they write
            _ => { if file.is_none() { file = Some(args[i].clone()); } i += 1; }
        }
    }
    let file = file.unwrap_or_else(|| {
        eprintln!("usage: chh batch FILE [--fail-fast] [--allow-write]");
        std::process::exit(2);
    });
    let raw = std::fs::read_to_string(util::expand_tilde(&file)).unwrap_or_else(|e| {
        eprintln!("chh batch: cannot read {}: {}", file, e);
        std::process::exit(2);
    });
    let tasks: Vec<String> = raw
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.to_string())
        .collect();
    println!("{} task(s) from {}", tasks.len(), file);
    let mut failed = 0usize;
    for (idx, task) in tasks.iter().enumerate() {
        let status = std::process::Command::new("/bin/sh").arg("-c").arg(task).status();
        let code = status.map(|s| s.code().unwrap_or(-1)).unwrap_or(-1);
        println!("[{}] {} -> {}", idx + 1, task, if code == 0 { "ok".to_string() } else { format!("exit {}", code) });
        if code != 0 {
            failed += 1;
            if fail_fast {
                println!("stopping (--fail-fast)");
                break;
            }
        }
    }
    if failed > 0 {
        std::process::exit(1);
    }
}

// ---------------- eyectl ----------------

const UINPUT: &str = "/dev/uinput";
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const BTN_LEFT: u16 = 0x110;
#[allow(dead_code)]
const KEY_MAX: u16 = 0x2ff;
const SCREEN_W: u32 = 1920;
const SCREEN_H: u32 = 1080;

// ioctl constants for uinput setup (linux/uinput.h).
const UI_SET_EVBIT: u64 = 0x40045564;
const UI_SET_KEYBIT: u64 = 0x40045565;
#[allow(dead_code)]
const UI_SET_RELBIT: u64 = 0x40045566;
const UI_SET_ABSBIT: u64 = 0x40045567;
const UI_DEV_CREATE: u64 = 0x5501;
const UI_DEV_DESTROY: u64 = 0x5502;
const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const SYN_REPORT: u16 = 0;

#[repr(C)]
struct InputEvent {
    tv_sec: i64,
    tv_usec: i64,
    type_: u16,
    code: u16,
    value: i32,
}

struct UinputDev {
    fd: i32,
}

impl UinputDev {
    fn new_mouse() -> Result<UinputDev, String> {
        if !std::path::Path::new(UINPUT).exists() {
            return Err(format!("{} not available (no desktop device)", UINPUT));
        }
        let fd = unsafe { libc::open(b"/dev/uinput\0".as_ptr() as *const i8, 2 /*O_RDWR*/) };
        if fd < 0 {
            return Err(format!("cannot open {}", UINPUT));
        }
        unsafe {
            // Enable: EV_KEY, EV_ABS
            for bit in [EV_KEY as u64, EV_ABS as u64] {
                if libc::ioctl(fd, UI_SET_EVBIT as libc::c_ulong, bit) < 0 {
                    libc::close(fd);
                    return Err("ioctl UI_SET_EVBIT failed".into());
                }
            }
            if libc::ioctl(fd, UI_SET_KEYBIT as libc::c_ulong, BTN_LEFT as libc::c_ulong) < 0 {
                libc::close(fd);
                return Err("ioctl UI_SET_KEYBIT failed".into());
            }
            for bit in [ABS_X as libc::c_ulong, ABS_Y as libc::c_ulong] {
                if libc::ioctl(fd, UI_SET_ABSBIT as libc::c_ulong, bit) < 0 {
                    libc::close(fd);
                    return Err("ioctl UI_SET_ABSBIT failed".into());
                }
            }
            // Legacy abs setup via UI_SET_ABSBIT + struct write is complex; the
            // uinput_user_dev write below sets min/max.
            let mut uud: [u8; 4096] = [0; 4096];
            // struct uinput_user_dev { char name[80]; __u16 id[4]; __u16 ff_effects_max; __s32 absmax[ABS_CNT]; __s32 absmin[...]; __s32 absfuzz; __s32 absflat; }
            let name = b"bb-eyectl\0";
            uud[..name.len()].copy_from_slice(name);
            // absmax[ABS_X]=SCREEN_W-1 at offset 80+8+2 = 90 + ABS_CNT*idx*4
            let abs_base = 90usize; // name[80] + id[4xu16] + ff_effects_max[u16]
            let idx = |axis: usize| abs_base + axis * 4; // absmax array
            let mut put = |arr_off: usize, val: i32| {
                uud[arr_off..arr_off + 4].copy_from_slice(&val.to_ne_bytes());
            };
            put(idx(0), (SCREEN_W - 1) as i32);
            put(idx(1), (SCREEN_H - 1) as i32);
            // absmin arrays follow absmax (ABS_CNT = 0x40 entries)
            let min_off = abs_base + 0x40 * 4; // absmin array (ABS_CNT=64 entries)
            put(min_off, 0);
            put(min_off + 4, 0);
            if libc::write(fd, uud.as_ptr() as *const libc::c_void, uud.len()) < 0 {
                libc::close(fd);
                return Err("uinput_user_dev write failed".into());
            }
            if libc::ioctl(fd, UI_DEV_CREATE as libc::c_ulong) < 0 {
                libc::close(fd);
                return Err("UI_DEV_CREATE failed".into());
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        Ok(UinputDev { fd })
    }

    fn emit(&self, type_: u16, code: u16, value: i32) -> Result<(), String> {
        let ev = InputEvent { tv_sec: 0, tv_usec: 0, type_, code, value };
        let ret = unsafe {
            libc::write(self.fd, &ev as *const InputEvent as *const libc::c_void, std::mem::size_of::<InputEvent>())
        };
        if ret < 0 {
            return Err("uinput write failed".into());
        }
        let syn = InputEvent { tv_sec: 0, tv_usec: 0, type_: EV_SYN, code: SYN_REPORT, value: 0 };
        unsafe {
            libc::write(self.fd, &syn as *const InputEvent as *const libc::c_void, std::mem::size_of::<InputEvent>());
        }
        Ok(())
    }

    fn move_to(&self, x: u32, y: u32) -> Result<(), String> {
        self.emit(EV_ABS, ABS_X, x as i32)?;
        self.emit(EV_ABS, ABS_Y, y as i32)
    }

    fn click(&self, x: u32, y: u32) -> Result<(), String> {
        self.move_to(x, y)?;
        std::thread::sleep(std::time::Duration::from_millis(50));
        self.emit(EV_KEY, BTN_LEFT, 1)?;
        std::thread::sleep(std::time::Duration::from_millis(30));
        self.emit(EV_KEY, BTN_LEFT, 0)
    }
}

impl Drop for UinputDev {
    fn drop(&mut self) {
        unsafe {
            libc::ioctl(self.fd, UI_DEV_DESTROY as libc::c_ulong);
            libc::close(self.fd);
        }
    }
}

// Linux keycodes for the ASCII subset eyectl types (us-qwerty).
fn ascii_keymap(c: char) -> Option<(u16, bool)> {
    // (keycode, needs_shift)
    let code = match c {
        'a'..='z' => return Some((30 + (c as u8 - b'a') as u16, false)),
        'A'..='Z' => return Some((30 + (c as u8 - b'A') as u16, true)),
        '1'..='9' => return Some(((c as u8 - b'1') as u16 + 2, false)),
        '0' => return Some((11, false)),
        '!' => return Some((2, true)),
        '@' => return Some((3, true)),
        '#' => return Some((4, true)),
        '$' => return Some((5, true)),
        '%' => return Some((6, true)),
        '^' => return Some((7, true)),
        '&' => return Some((8, true)),
        '*' => return Some((9, true)),
        '(' => return Some((10, true)),
        ')' => return Some((11, true)),
        ' ' => return Some((57, false)),
        '-' => return Some((12, false)),
        '_' => return Some((12, true)),
        '=' => return Some((13, false)),
        '+' => return Some((13, true)),
        '[' => return Some((26, false)),
        '{' => return Some((26, true)),
        ']' => return Some((27, false)),
        '}' => return Some((27, true)),
        ';' => return Some((39, false)),
        ':' => return Some((39, true)),
        '\'' => return Some((40, false)),
        '"' => return Some((40, true)),
        '`' => return Some((41, false)),
        '~' => return Some((41, true)),
        '\\' => return Some((43, false)),
        '|' => return Some((43, true)),
        ',' => return Some((51, false)),
        '<' => return Some((51, true)),
        '.' => return Some((52, false)),
        '>' => return Some((52, true)),
        '/' => return Some((53, false)),
        '?' => return Some((53, true)),
        '\n' => return Some((28, false)),
        '\t' => return Some((15, false)),
        _ => return None,
    };
    let _ = code;
    None
}

const KEY_LEFTSHIFT: u16 = 42;
const KEY_LEFTCTRL: u16 = 29;
const KEY_ENTER: u16 = 28;
const KEY_TAB: u16 = 15;
const KEY_ESC: u16 = 1;
const KEY_BACKSPACE: u16 = 14;

impl UinputDev {
    fn new_keyboard() -> Result<UinputDev, String> {
        if !std::path::Path::new(UINPUT).exists() {
            return Err(format!("{} not available (no desktop device)", UINPUT));
        }
        let fd = unsafe { libc::open(b"/dev/uinput\0".as_ptr() as *const i8, 2) };
        if fd < 0 {
            return Err(format!("cannot open {} (permission denied?)", UINPUT));
        }
        unsafe {
            if libc::ioctl(fd, UI_SET_EVBIT as libc::c_ulong, EV_KEY as libc::c_ulong) < 0 {
                libc::close(fd);
                return Err("ioctl UI_SET_EVBIT failed".into());
            }
            for code in 1u16..=248u16 {
                libc::ioctl(fd, UI_SET_KEYBIT as libc::c_ulong, code as libc::c_ulong);
            }
            let mut uud: [u8; 2048] = [0; 2048];
            let name = b"bb-eyectl-kbd\0";
            uud[..name.len()].copy_from_slice(name);
            if libc::write(fd, uud.as_ptr() as *const libc::c_void, uud.len()) < 0 {
                libc::close(fd);
                return Err("uinput_user_dev write failed".into());
            }
            if libc::ioctl(fd, UI_DEV_CREATE as libc::c_ulong) < 0 {
                libc::close(fd);
                return Err("UI_DEV_CREATE failed".into());
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        Ok(UinputDev { fd })
    }

    fn tap(&self, code: u16) -> Result<(), String> {
        self.emit(EV_KEY, code, 1)?;
        std::thread::sleep(std::time::Duration::from_millis(10));
        self.emit(EV_KEY, code, 0)
    }

    fn type_text(&self, text: &str) -> Result<(), String> {
        for c in text.chars() {
            match ascii_keymap(c) {
                Some((code, shift)) => {
                    if shift {
                        self.emit(EV_KEY, KEY_LEFTSHIFT, 1)?;
                        self.tap(code)?;
                        self.emit(EV_KEY, KEY_LEFTSHIFT, 0)?;
                    } else {
                        self.tap(code)?;
                    }
                }
                None => return Err(format!("cannot type '{}' (us-qwerty ASCII only)", c)),
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        Ok(())
    }

    fn press_named(&self, name: &str) -> Result<(), String> {
        match name {
            "enter" | "return" => self.tap(KEY_ENTER),
            "tab" => self.tap(KEY_TAB),
            "esc" | "escape" => self.tap(KEY_ESC),
            "backspace" => self.tap(KEY_BACKSPACE),
            "ctrl+a" | "ctrl-a" => {
                self.emit(EV_KEY, KEY_LEFTCTRL, 1)?;
                self.tap(30)?;
                self.emit(EV_KEY, KEY_LEFTCTRL, 0)
            }
            "ctrl+c" | "ctrl-c" => {
                self.emit(EV_KEY, KEY_LEFTCTRL, 1)?;
                self.tap(46)?;
                self.emit(EV_KEY, KEY_LEFTCTRL, 0)
            }
            other => Err(format!("unknown key '{}' (enter tab esc backspace ctrl+a ctrl+c)", other)),
        }
    }
}

pub fn eyectl(args: &[String]) {
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("");
    let result = match cmd {
        "click" => {
            let x: u32 = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
            let y: u32 = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(0);
            match UinputDev::new_mouse() {
                Ok(dev) => dev.click(x.min(SCREEN_W - 1), y.min(SCREEN_H - 1)),
                Err(e) => Err(e),
            }
        }
        "type" => {
            let text = args.get(1).cloned().unwrap_or_default();
            if text.is_empty() {
                Err("usage: chh eyectl type TEXT".to_string())
            } else {
                match UinputDev::new_keyboard() {
                    Ok(dev) => dev.type_text(&text),
                    Err(e) => Err(e),
                }
            }
        }
        "key" => {
            let name = args.get(1).cloned().unwrap_or_default();
            match UinputDev::new_keyboard() {
                Ok(dev) => dev.press_named(&name),
                Err(e) => Err(e),
            }
        }
        _ => {
            eprintln!("usage: chh eyectl click X Y | type TEXT | key enter|tab|esc|ctrl+a|ctrl+c (1920x1080 abs pointer)");
            std::process::exit(2);
        }
    };
    match result {
        Ok(()) => println!("ok"),
        Err(e) => {
            eprintln!("chh eyectl: {}", e);
            std::process::exit(3);
        }
    }
}

fn die(msg: String) -> ! {
    eprintln!("chh mem: {}", msg);
    std::process::exit(2);
}


