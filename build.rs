// Embed assets\icon.ico as the exe's Win32 icon resource (Explorer / taskbar /
// shortcuts). The winres crate insists on the Windows SDK's rc.exe here, so we
// drive the windres.exe that ships with rustup's mingw-as component and hand
// the resulting COFF object straight to the linker (the toolchain is the
// x86_64-pc-windows-gnu one, which cannot consume MSVC .res files).
// Note: .rc syntax treats backslashes as escapes, so paths use forward slashes.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    #[cfg(windows)]
    {
        use std::path::PathBuf;
        let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
        let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
        let ico = manifest.join("assets").join("icon.ico");
        let ico_fwd = ico.display().to_string().replace('\\', "/");
        let rc = out_dir.join("razer-tray.rc");
        let obj = out_dir.join("razer-tray.res.o");
        // Numeric id 1: Explorer / LoadImage look for the icon GROUP at id 1;
        // a named token like MAINICON leaves the group missing (exe then shows
        // the generic blank icon — user report 2026-12-29).
        //
        // RT_MANIFEST (type 24, id 1): opts the process into Common Controls v6
        // so the GUI window's sliders / combo boxes render with modern visual
        // styles instead of the grey Win95 look.
        let vsmf = out_dir.join("razer-tray.manifest");
        std::fs::write(
            &vsmf,
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0" processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#,
        )
        .expect("write manifest");
        let vsmf_fwd = vsmf.display().to_string().replace('\\', "/");
        std::fs::write(
            &rc,
            format!("1 ICON \"{ico_fwd}\"\n1 24 \"{vsmf_fwd}\"\n"),
        )
        .expect("write resource.rc");
        match std::process::Command::new("windres.exe")
            .args(["-O", "coff", "-o", obj.to_str().unwrap(), rc.to_str().unwrap()])
            .status()
        {
            Ok(s) if s.success() => println!("cargo:rustc-link-arg={}", obj.display()),
            Ok(_) => println!("cargo:warning=windres failed; exe built without icon"),
            Err(_) => println!("cargo:warning=windres.exe not found; exe built without icon"),
        }
    }
}