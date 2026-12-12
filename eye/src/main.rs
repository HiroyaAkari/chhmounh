use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, SystemTime};

fn home() -> PathBuf { PathBuf::from(env::var("HOME").unwrap_or_default()) }
fn shots() -> PathBuf { let d = home().join("Claude/5_system/screen-eye/shots"); let _ = fs::create_dir_all(&d); d }
fn latest() -> PathBuf { shots().join("latest.png") }

fn shot() -> Result<PathBuf, String> {
    let pics = home().join("Pictures");
    let start = SystemTime::now();
    let out = Command::new("gdbus").args(["call", "--session", "--dest", "org.freedesktop.portal.Desktop", "--object-path", "/org/freedesktop/portal/desktop", "--method", "org.freedesktop.portal.Screenshot.Screenshot", "", "{\"interactive\": <false>}"]).output().map_err(|e| e.to_string())?;
    if !out.status.success() { return Err(String::from_utf8_lossy(&out.stderr).to_string()); }
    for _ in 0..40 {
        sleep(Duration::from_millis(250));
        if let Ok(rd) = fs::read_dir(&pics) {
            for e in rd.flatten() {
                let p = e.path();
                let is_png = p.extension().and_then(|x| x.to_str()) == Some("png");
                let new = e.metadata().and_then(|m| m.modified()).map(|t| t >= start).unwrap_or(false);
                if is_png && new {
                    sleep(Duration::from_millis(400));
                    fs::copy(&p, latest()).map_err(|e| e.to_string())?;
                    return Ok(latest());
                }
            }
        }
    }
    Err("no new screenshot appeared in Pictures".to_string())
}

fn run_ocr(img: &PathBuf, extra: &str) -> Result<String, String> {
    for lang in ["eng+khm", "eng"] {
        let mut c = Command::new("tesseract");
        c.arg(img).arg("stdout").args(["-l", lang]);
        if !extra.is_empty() { c.arg(extra); }
        match c.output() {
            Ok(o) if o.status.success() => return Ok(String::from_utf8_lossy(&o.stdout).to_string()),
            Ok(_) => continue,
            Err(e) => return Err(format!("tesseract not found: {}", e)),
        }
    }
    Err("tesseract failed".to_string())
}

fn get_image(args: &[String]) -> Result<PathBuf, String> {
    if args.iter().any(|a| a.as_str() == "--last") { Ok(latest()) } else { shot() }
}

fn find(img: &PathBuf, word: &str) -> Result<String, String> {
    let tsv = run_ocr(img, "tsv")?;
    let w = word.to_lowercase();
    let mut out = Vec::new();
    for line in tsv.lines().skip(1) {
        let c: Vec<&str> = line.split("\t").collect();
        if c.len() < 12 { continue; }
        if c[11].to_lowercase().contains(&w) {
            let n = |i: usize| c[i].parse::<i32>().unwrap_or(0);
            out.push(format!("{} at x={} y={} (box {}x{}, conf {})", c[11], n(6) + n(8) / 2, n(7) + n(9) / 2, n(8), n(9), c[10]));
        }
    }
    if out.is_empty() { Ok("not found".to_string()) } else { Ok(out.join("\n")) }
}

fn crop(rest: &[String]) -> Result<String, String> {
    let nums: Vec<&String> = rest.iter().filter(|a| !a.starts_with("--")).collect();
    if nums.len() < 4 { return Err("crop needs X Y W H".to_string()); }
    let img = get_image(rest)?;
    let out = shots().join("crop.png");
    let vf = format!("crop={}:{}:{}:{},scale=iw*2:ih*2", nums[2], nums[3], nums[0], nums[1]);
    let ff = home().join(".local/bin/ffmpeg");
    let st = Command::new(ff).args(["-y", "-loglevel", "error", "-i"]).arg(&img).args(["-vf", &vf]).arg(&out).status().map_err(|e| e.to_string())?;
    if !st.success() { return Err("ffmpeg crop failed".to_string()); }
    run_ocr(&out, "")
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let cmd = args.get(0).cloned().unwrap_or_default();
    let rest: Vec<String> = args.iter().skip(1).cloned().collect();
    let res = match cmd.as_str() {
        "shot" => shot().map(|p| p.display().to_string()),
        "text" => get_image(&rest).and_then(|p| run_ocr(&p, "")),
        "find" => {
            let w = rest.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_default();
            get_image(&rest).and_then(|p| find(&p, &w))
        }
        "crop" => crop(&rest),
        _ => Err("usage: eye shot | text [--last] | find WORD [--last] | crop X Y W H [--last]".to_string()),
    };
    match res {
        Ok(s) => println!("{}", s.trim_end()),
        Err(e) => { eprintln!("error: {}", e); std::process::exit(1); }
    }
}
