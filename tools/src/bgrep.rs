//! bgrep: fast single-file search with match cap and context.
//! bgrep [--hex] [--max N] [--ctx N] PATTERN FILE

use std::fs;

pub const DEFAULT_MAX: usize = 50;
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

pub fn run(args: &[String]) {
    let mut hex = false;
    let mut max = DEFAULT_MAX;
    let mut ctx = 0usize;
    let mut pos: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--hex" => hex = true,
            "--max" => {
                max = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or_else(|| die_arg("--max"));
                i += 1;
            }
            "--ctx" => {
                ctx = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or_else(|| die_arg("--ctx"));
                i += 1;
            }
            other => pos.push(other.to_string()),
        }
        i += 1;
    }
    if pos.len() != 2 {
        eprintln!("usage: chh bgrep [--hex] [--max N] [--ctx N] PATTERN FILE");
        std::process::exit(2);
    }
    let (pattern, file) = (pos[0].clone(), pos[1].clone());
    let md = fs::metadata(&file).unwrap_or_else(|e| crate::util::die(&e.to_string()));
    if md.len() > MAX_FILE_BYTES {
        crate::util::die("file too large");
    }
    let re = regex::Regex::new(&pattern).unwrap_or_else(|e| crate::util::die(&format!("bad pattern: {}", e)));
    if hex {
        let bytes = fs::read(&file).unwrap_or_else(|e| crate::util::die(&e.to_string()));
        let hexstr: String = bytes.iter().map(|b| format!("{:02x}", b)).collect();
        let mut count = 0;
        for (offset, m) in re.find_iter(&hexstr).enumerate() {
            if count >= max {
                println!("... more matches suppressed (--max {})", max);
                break;
            }
            println!("0x{:x}: {}", m.start() / 2, m.as_str());
            count += 1;
            let _ = offset;
        }
        println!("{} match(es)", count);
        return;
    }
    let content = fs::read_to_string(&file).unwrap_or_else(|_| {
        // binary-ish: fall back to lossy
        String::from_utf8_lossy(&fs::read(&file).unwrap_or_default()).to_string()
    });
    let lines: Vec<&str> = content.lines().collect();
    let mut shown: Vec<usize> = Vec::new();
    let mut count = 0usize;
    for (ln, line) in lines.iter().enumerate() {
        if re.is_match(line) {
            count += 1;
            if count > max {
                println!("... more matches suppressed (--max {})", max);
                break;
            }
            for c in ln.saturating_sub(ctx)..=(ln + ctx).min(lines.len().saturating_sub(1)) {
                if !shown.contains(&c) {
                    shown.push(c);
                }
            }
        }
    }
    let mut sorted = shown;
    sorted.sort_unstable();
    let mut last = None;
    for c in sorted {
        if last.map(|l: usize| c > l + 1).unwrap_or(false) {
            println!("--");
        }
        println!("{}: {}", c + 1, lines[c]);
        last = Some(c);
    }
    if count == 0 {
        std::process::exit(1);
    }
}

fn die_arg(flag: &str) -> ! {
    eprintln!("error: {} needs a value", flag);
    std::process::exit(2);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_size_guard_constant() {
        assert_eq!(MAX_FILE_BYTES, 67_108_864);
    }
}
