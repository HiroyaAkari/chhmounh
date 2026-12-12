//! `bb img` — image conversion via the pure-Rust pipeline (v1.6). Replaces the
//! embedded `python3 -c "import imgops; ..."` calls the old cloudeye/shotcmd
//! stack made, and the ffmpeg dependency for crops.
//!
//!   bb img convert IN OUT [--quality Q] [--max-dim N]
//!   bb img info IN
//!   bb img crop IN OUT X Y W H [--scale S] [--quality Q]
//!   bb img b64 IN          (base64 to stdout, for pipes)

use chhaitap::img;
use std::path::PathBuf;

fn usage() -> ! {
    eprintln!("usage: bb img convert IN OUT [--quality Q] [--max-dim N] | info IN | crop IN OUT X Y W H [--scale S] [--quality Q] | b64 IN");
    std::process::exit(2);
}

fn read_input(p: &str) -> Vec<u8> {
    let path = PathBuf::from(p);
    let data = std::fs::read(&path).unwrap_or_else(|e| {
        eprintln!("bb img: cannot read {}: {}", path.display(), e);
        std::process::exit(2);
    });
    if data.is_empty() {
        eprintln!("bb img: {} is empty", path.display());
        std::process::exit(2);
    }
    data
}

pub fn run(args: &[String]) {
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("");
    match cmd {
        "convert" => convert(&args[1..]),
        "info" => info(args.get(1).map(|s| s.as_str()).unwrap_or_else(|| usage())),
        "crop" => crop(&args[1..]),
        "b64" => {
            let data = read_input(args.get(1).map(|s| s.as_str()).unwrap_or_else(|| usage()));
            use base64::Engine as _;
            print!("{}", base64::engine::general_purpose::STANDARD.encode(&data));
        }
        "--selftest" => selftest(),
        _ => usage(),
    }
}

fn convert(args: &[String]) {
    let mut input = None;
    let mut output = None;
    let mut quality: u8 = 82;
    let mut max_dim: u32 = 0;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--quality" => { quality = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(82); i += 2; }
            "--max-dim" => { max_dim = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(0); i += 2; }
            _ => {
                if input.is_none() { input = Some(args[i].clone()); }
                else if output.is_none() { output = Some(args[i].clone()); }
                i += 1;
            }
        }
    }
    let (input, output) = match (input, output) {
        (Some(a), Some(b)) => (a, b),
        _ => usage(),
    };
    let data = read_input(&input);
    let jpeg = img::to_jpeg(&data, max_dim, quality).unwrap_or_else(|e| {
        eprintln!("bb img: {}", e);
        std::process::exit(2);
    });
    let out_path = PathBuf::from(&output);
    img::write_file(&out_path, &jpeg).unwrap_or_else(|e| {
        eprintln!("bb img: cannot write {}: {}", out_path.display(), e);
        std::process::exit(2);
    });
    println!("converted {} -> {} ({} bytes, jpeg q{})", input, out_path.display(), jpeg.len(), quality);
}

fn info(path: &str) {
    let data = read_input(path);
    let mime = img::detect_mime(&data).unwrap_or("unknown");
    let dims = img::dimensions(&data).map(|(w, h)| format!("{}x{}", w, h)).unwrap_or_else(|| "?x?".into());
    println!("{} {} {} bytes", mime, dims, data.len());
}

fn crop(args: &[String]) {
    let mut nums: Vec<u32> = Vec::new();
    let mut paths: Vec<String> = Vec::new();
    let mut scale: u32 = 0;
    let mut quality: u8 = 82;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--scale" => { scale = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(0); i += 2; }
            "--quality" => { quality = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(82); i += 2; }
            _ => {
                if args[i].parse::<u32>().is_ok() && nums.len() < 4 {
                    nums.push(args[i].parse().unwrap());
                } else {
                    paths.push(args[i].clone());
                }
                i += 1;
            }
        }
    }
    if paths.len() < 2 || nums.len() != 4 {
        usage();
    }
    let data = read_input(&paths[0]);
    let out = img::crop(&data, nums[0], nums[1], nums[2], nums[3], scale, quality).unwrap_or_else(|e| {
        eprintln!("bb img: {}", e);
        std::process::exit(2);
    });
    let out_path = PathBuf::from(&paths[1]);
    img::write_file(&out_path, &out).unwrap_or_else(|e| {
        eprintln!("bb img: cannot write {}: {}", out_path.display(), e);
        std::process::exit(2);
    });
    println!("cropped {} {} -> {} ({} bytes)", paths[0], nums.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(" "), out_path.display(), out.len());
}

fn selftest() {
    // round trip: png -> jpeg -> crop -> info
    let dir = std::env::temp_dir().join(format!("bb-img-selftest-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let png_path = dir.join("t.png");
    let jpg_path = dir.join("t.jpg");
    std::fs::write(&png_path, chhaitap::img::make_png_gradient(64, 48)).unwrap();
    convert(&[png_path.to_string_lossy().into_owned(), jpg_path.to_string_lossy().into_owned(), "--quality".into(), "80".into()]);
    info(&jpg_path.to_string_lossy());
    crop(&[jpg_path.to_string_lossy().into_owned(), dir.join("c.jpg").to_string_lossy().into_owned(), "10".into(), "10".into(), "20".into(), "20".into()]);
    let _ = std::fs::remove_dir_all(&dir);
    println!("img selftest ok");
}
