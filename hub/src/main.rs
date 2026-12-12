//! chh-hub binary — the local WebSocket hub. Rust port of hub_auto.py +
//! hub_mem.py (the live hub sources were pyc-only in the archive; behavior
//! was reconstructed from logs, status.json samples and embedded strings).
//! v1.1: LAN mesh auto-discovery (see mesh.rs) — hubs on the same network
//! link automatically and route frames between machines as `name@hub`.

use chhhub::mesh::{self, MeshConfig, StaticPeer};
use chhhub::server::{spawn_hub, HubConfig};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::exit;

fn usage() -> ! {
    eprintln!("usage: chh-hub [--port N] [--dir DIR] [--token-file FILE] [--memd-run DIR] [--memd-base DIR] [--memd-cmd CMD]");
    eprintln!("            [--mesh on|off] [--mesh-port N] [--mesh-peers LIST] [--selftest]");
    eprintln!("  env: CHH_HUB_PORT (default 8788), CHH_HUB_DIR (default ~/.chhmounh/hub), CHH_HUB_TOKEN or ~/.chhmounh/token");
    eprintln!("       CHH_MESH=off disables LAN auto-discovery; CHH_MESH_PORT (default 48443),");
    eprintln!("       CHH_MESH_NAME (display name; default hostname), CHH_MESH_PEERS=ip:port:token[:id],...");
    exit(2);
}

/// Build the mesh config from flags/env. Default: ON, UDP beacons on the
/// mesh port, no static pins — pure zero-config discovery.
fn mesh_config(flag: Option<String>) -> MeshConfig {
    let enabled = match flag.as_deref() {
        Some("off") | Some("0") | Some("no") | Some("false") => false,
        Some("on") | Some("1") | Some("yes") | Some("true") => true,
        _ => {
            let env = std::env::var("CHH_MESH").unwrap_or_default();
            !matches!(env.trim().to_ascii_lowercase().as_str(), "off" | "0" | "no" | "false")
        }
    };
    if !enabled {
        return MeshConfig::default();
    }
    let port = std::env::var("CHH_MESH_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(mesh::MESH_PORT);
    let peers: Vec<StaticPeer> = std::env::var("CHH_MESH_PEERS")
        .unwrap_or_default()
        .split(',')
        .filter(|s| !s.trim().is_empty())
        .filter_map(mesh::parse_static_peer)
        .collect();
    // Static pins replace UDP discovery (deterministic, e.g. across subnets).
    let beacon = if peers.is_empty() {
        Some(SocketAddr::from(([255, 255, 255, 255], port)))
    } else {
        None
    };
    MeshConfig { enabled: true, port, beacon, peers }
}

fn main() {
    let mut port: u16 = std::env::var("CHH_HUB_PORT").or_else(|_| std::env::var("BB_HUB_PORT")).ok().and_then(|p| p.parse().ok()).unwrap_or(8788);
    let mut dir: PathBuf = std::env::var("CHH_HUB_DIR").or_else(|_| std::env::var("BB_HUB_DIR")).map(PathBuf::from).unwrap_or_else(|_| {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        PathBuf::from(home).join(".chhmounh").join("hub")
    });
    let mut token_file: Option<PathBuf> = None;
    let mut memd_cmd = std::env::var("MEMD_CMD").ok();
    let mut memd_base = std::env::var("MEMD_BASE").ok().map(PathBuf::from);
    let mut memd_run = std::env::var("MEMD_RUN").ok().map(PathBuf::from);
    let mut selftest = false;
    let mut mesh_flag: Option<String> = None;
    let mut mesh_port_override: Option<u16> = None;
    let mut mesh_peers_override: Vec<String> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" => port = args.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| usage()),
            "--dir" => dir = args.next().map(PathBuf::from).unwrap_or_else(|| usage()),
            "--token-file" => token_file = Some(args.next().map(PathBuf::from).unwrap_or_else(|| usage())),
            "--memd-run" => memd_run = Some(args.next().map(PathBuf::from).unwrap_or_else(|| usage())),
            "--memd-base" => memd_base = Some(args.next().map(PathBuf::from).unwrap_or_else(|| usage())),
            "--memd-cmd" => memd_cmd = Some(args.next().unwrap_or_else(|| usage())),
            "--mesh" => mesh_flag = Some(args.next().unwrap_or_else(|| usage())),
            "--mesh-port" => mesh_port_override = args.next().and_then(|v| v.parse().ok()),
            "--mesh-peers" => {
                mesh_peers_override = args.next().map(|s| s.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect()).unwrap_or_default();
            }
            "--selftest" => selftest = true,
            _ => usage(),
        }
    }

    if selftest {
        // The library unit tests cover sha1/b64/ws/redact/protocol; here we
        // verify the spawn/stop lifecycle on an ephemeral port.
        let dir = tempfile_dir();
        let cfg = HubConfig {
            port: 0,
            dir: dir.clone(),
            token: "selftest-token".into(),
            memd_run: None,
            memd_base: None,
            memd_cmd: None,
            mesh: MeshConfig::default(),
        };
        let handle = spawn_hub(cfg).expect("spawn hub");
        let port = handle.port;
        let conn = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect hub");
        drop(conn);
        handle.stop();
        println!("chh-hub selftest ok (served on port {})", port);
        return;
    }

    let token = match (&std::env::var("CHH_HUB_TOKEN").or_else(|_| std::env::var("BB_HUB_TOKEN")), token_file) {
        (Ok(t), _) if !t.trim().is_empty() => t.trim().to_string(),
        (_, Some(f)) => std::fs::read_to_string(&f)
            .unwrap_or_else(|_| {
                eprintln!("error: hub token file is empty/unreadable");
                exit(1);
            })
            .trim()
            .to_string(),
        _ => {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
            match std::fs::read_to_string(PathBuf::from(&home).join(".chhmounh/token")) {
                Ok(t) if !t.trim().is_empty() => t.trim().to_string(),
                _ => {
                    eprintln!("error: hub token file is empty/unreadable (set BB_HUB_TOKEN or create ~/.chhmounh/hub-token)");
                    exit(1);
                }
            }
        }
    };

    let mut mesh_cfg = mesh_config(mesh_flag);
    if let Some(p) = mesh_port_override {
        mesh_cfg.port = p;
    }
    if !mesh_peers_override.is_empty() {
        mesh_cfg.peers = mesh_peers_override.iter().filter_map(|s| mesh::parse_static_peer(s)).collect();
        mesh_cfg.beacon = None;
    }
    let cfg = HubConfig {
        port,
        dir,
        token,
        memd_run,
        memd_base,
        memd_cmd,
        mesh: mesh_cfg,
    };
    // v1.6: spawn_hub binds early, so `--port 0` (ephemeral) announces the
    // port actually bound, not the configured 0.
    let hub = chhhub::server::spawn_hub(cfg.clone()).expect("hub init");
    let mesh_note = match hub.mesh_port {
        Some(p) => format!(", mesh 0.0.0.0:{} (LAN auto-discovery ON)", p),
        None => ", mesh off".to_string(),
    };
    eprintln!("chh-hub listening on 127.0.0.1:{}{} dir={:?}", hub.port, mesh_note, cfg.dir);
    println!("chh-hub listening on 127.0.0.1:{}{}", hub.port, mesh_note);
    let _ = std::io::Write::flush(&mut std::io::stdout());
    hub.join();
}

fn tempfile_dir() -> PathBuf {
    let base = std::env::temp_dir();
    let d = base.join(format!("chh-hub-selftest-{}", std::process::id()));
    std::fs::create_dir_all(&d).ok();
    d
}
