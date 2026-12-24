//! Prints this machine's monitors and what each says about its power.
fn main() {
    for m in tablex_render::monitors() {
        let t = std::time::Instant::now();
        let p = tablex_render::monitor_power(&m.id);
        println!(
            "{} {}x{} primary={} -> {} ({:?})",
            m.id,
            m.width,
            m.height,
            m.primary,
            p.label(),
            t.elapsed()
        );
    }
}
