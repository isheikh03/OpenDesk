//! Puts the icon, and the name and version people see in a file's properties, into the
//! Windows program. Nothing to do for other systems.

use std::path::Path;

fn main() {
    let icon = Path::new("../../packaging/windows/opendesk.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let numbers: Vec<&str> = version.split(['.', '-']).take(3).collect();
    let numeric = format!("{},0", numbers.join(","));
    let icon = icon
        .canonicalize()
        .expect("the icon is missing: run packaging/icons/make-icons.py")
        .display()
        .to_string()
        .replace('\\', "/");
    let script = format!(
        r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {numeric}
PRODUCTVERSION {numeric}
FILEOS 0x40004
FILETYPE 0x1
{{
  BLOCK "StringFileInfo"
  {{
    BLOCK "040904B0"
    {{
      VALUE "CompanyName", "OpenDesk contributors"
      VALUE "FileDescription", "OpenDesk"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "opendesk"
      VALUE "LegalCopyright", "AGPL-3.0-or-later"
      VALUE "OriginalFilename", "OpenDesk.exe"
      VALUE "ProductName", "OpenDesk"
      VALUE "ProductVersion", "{version}"
    }}
  }}
  BLOCK "VarFileInfo"
  {{
    VALUE "Translation", 0x0409, 1200
  }}
}}
"#
    );
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("opendesk.rc");
    std::fs::write(&out, script).unwrap();
    embed_resource::compile(&out, embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
