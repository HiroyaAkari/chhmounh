//! PSMux — portable tmux-style session multiplexer for Chhmounh_V1 (see
//! docs/DESIGN-PSMUX.md). Bin entry; all logic lives in the lib so tests can
//! drive the daemon in-process.

fn main() {
    psmux::cli::main();
}
