//! An XFL folder's library paths stay inside the package (release audit A9): upstream split them
//! on `/` only, so `LIBRARY/..\..\x` read a file outside the package folder.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::import::inside_package;

#[test]
fn every_spelling_of_a_path_outside_the_package_is_refused() {
    let refused = [
        // The audit's case, and the other ways up and out.
        r"LIBRARY/..\..\x",
        r"LIBRARY/..\..\secret.png",
        "LIBRARY/../../secret.png",
        r"LIBRARY/..\../secret.png",
        r"LIBRARY\..\..\secret.png",
        r"bin/..\..\secret.png",
        "..",
        r"..\DOMDocument.xml",
        // Windows drops trailing dots and spaces, so these are `..` too.
        r"LIBRARY/.. \.. \secret.png",
        r"LIBRARY/..   \secret.png",
        r"LIBRARY/...\secret.png",
        r"LIBRARY/. \secret.png",
        r"LIBRARY/.\secret.png",
        // Absolute and rooted paths.
        "/etc/passwd",
        r"\Windows\win.ini",
        r"LIBRARY/\secret.png",
        "LIBRARY//secret.png",
        // Drives and streams.
        r"C:\secret.png",
        "C:secret.png",
        "LIBRARY/C:secret.png",
        r"LIBRARY/photo.png:hidden",
        // Other computers and device namespaces.
        r"\\192.0.2.1\share\x.png",
        "//192.0.2.1/share/x.png",
        r"\\?\C:\secret.png",
        r"\\?\UNC\192.0.2.1\share\x.png",
        r"\\.\pipe\x",
        r"\??\C:\secret.png",
        r"\??\UNC\192.0.2.1\share\x.png",
        "/??/UNC/192.0.2.1/share/x.png",
        r"LIBRARY/\\192.0.2.1\share\x.png",
        // Control characters.
        "LIBRARY/a\0b.png",
        "LIBRARY/a\nb.png",
        "",
    ];
    for p in refused {
        assert!(!inside_package(p), "{p:?} must be refused");
    }
    if cfg!(windows) {
        for p in ["LIBRARY/CON", "LIBRARY/nul.png", "LIBRARY/Art/com1.wav", r"bin\LPT9.dat", "LIBRARY/aux .png", "LIBRARY/COM\u{b9}.png", "LIBRARY/conin$"] {
            assert!(!inside_package(p), "{p:?}: a device must be refused");
        }
    }
    for p in ["DOMDocument.xml", "LIBRARY/Art/photo.png", "bin/M 1 1.dat", "LIBRARY/a..b.png", "LIBRARY/.hidden.png", "LIBRARY/Characters/Ball.xml", "LIBRARY/console.png", "LIBRARY/com10.png", "LIBRARY/Art/photo. png"] {
        assert!(inside_package(p), "{p:?} is a file of the package");
    }
}

/// A real XFL folder on disk whose library names files outside it. Each would be read (the file is
/// there) if the path were taken; each reads as missing instead, and the one inside still imports.
#[test]
fn an_xfl_folder_never_reads_a_file_outside_itself() {
    let root = std::env::temp_dir().join(format!("anicraft-xfl-a9-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let pkg = root.join("pkg");
    let doc = pkg.join("doc");
    std::fs::create_dir_all(doc.join("LIBRARY").join("Art")).unwrap();
    std::fs::create_dir_all(doc.join("bin")).unwrap();
    let png = png_1x1();
    // Where the traversals land: `doc/LIBRARY/../../secret.png` is `pkg/secret.png`.
    std::fs::write(pkg.join("secret.png"), &png).unwrap();
    std::fs::write(doc.join("LIBRARY").join("Art").join("ok.png"), &png).unwrap();
    std::fs::write(pkg.join("evil.xml"), r#"<DOMSymbolItem name="evil" symbolType="graphic"><timeline><DOMTimeline name="evil"/></timeline></DOMSymbolItem>"#).unwrap();
    // The same file through the package, to show the traversals would find it.
    assert!(doc.join("LIBRARY").join("..").join("..").join("secret.png").is_file());
    let hrefs = [r"..\..\secret.png", r"..\../secret.png", r".. \.. \secret.png", r"Art\..\..\..\secret.png"];
    let mut media = String::new();
    for (i, h) in hrefs.iter().enumerate() {
        media.push_str(&format!(r#"<DOMBitmapItem name="x{i}.png" href="{h}"/>"#));
    }
    media.push_str(r#"<DOMBitmapItem name="d.png" bitmapDataHRef="..\..\secret.png"/>"#);
    media.push_str(r#"<DOMBitmapItem name="Art/ok.png" href="Art/ok.png"/>"#);
    let xml = format!(
        r#"<DOMDocument width="100" height="100"><symbols><Include href="..\..\evil.xml"/></symbols><media>{media}</media><timelines><DOMTimeline name="Scene 1"><layers><DOMLayer name="L"><frames><DOMFrame index="0"><elements/></DOMFrame></frames></DOMLayer></layers></DOMTimeline></timelines></DOMDocument>"#
    );
    std::fs::write(doc.join("DOMDocument.xml"), xml).unwrap();
    let (d, report) = crate::import_path(&doc).unwrap();
    assert_eq!(d.bitmaps.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["ok.png"], "only the bitmap inside the package");
    assert_eq!(report.skipped.get("missing bitmap files"), Some(&(hrefs.len() + 1)), "{:?}", report.skipped);
    assert_eq!(report.skipped.get("missing library files"), Some(&1), "{:?}", report.skipped);
    assert_eq!(d.library.len(), 0, "the symbol outside the package isn't read");
    let _ = std::fs::remove_dir_all(&root);
}

fn png_1x1() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = rusty_png::Encoder::new(&mut out, 1, 1);
        enc.set_color(rusty_png::ColorType::Rgba);
        enc.set_depth(rusty_png::BitDepth::Eight);
        let mut wr = enc.write_header().unwrap();
        wr.write_image_data(&[255, 0, 0, 255]).unwrap();
    }
    out
}
