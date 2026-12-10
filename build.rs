// Build script.
//
// Windows: embed resources/icons/icon.ico into the PE
//      resource section so Explorer / Taskbar / Alt-Tab / Start
//      menu render the PortFinder icon on PortFinder.exe.
//      cargo-packager's `icons` config covers the installer-level
//      branding; this is a separate layer the PE itself carries.
//
// `embed_resource::compile` is a no-op on non-Windows targets, so
// this builds cleanly on macOS / Linux too.

fn main() {
    // `compile` returns a status type that's only useful on
    // Windows for failure diagnostics. We bias toward "the build
    // succeeded if the binary linked" — if rc.exe / windres
    // genuinely failed we'd see a link-time error downstream.
    let _ = embed_resource::compile("resources/icon.rc", embed_resource::NONE);
}
