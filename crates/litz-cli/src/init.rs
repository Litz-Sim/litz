//! `litz init [dir]`: scaffold `litz.toml`, a minimal `diagram.json`, and
//! `.github/workflows/litz.yml` by inspecting existing firmware manifests.

use std::fs;
use std::path::Path;

/// Detected firmware project flavor used to pick a sensible default board and
/// firmware path when scaffolding a new Litz project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedProject {
    pub part_type: &'static str,
    pub firmware: String,
    pub build_cmd: Option<&'static str>,
}

/// Inspects `dir` for `Cargo.toml`, `platformio.ini`, `sdkconfig`, or `.bin`/`.elf`
/// images to infer the target MCU and firmware path.
pub fn detect(dir: &Path) -> DetectedProject {
    if let Ok(pio) = fs::read_to_string(dir.join("platformio.ini")) {
        let lower = pio.to_lowercase();
        let part_type = if lower.contains("esp32-c6") || lower.contains("esp32c6") {
            "board-esp32-c6"
        } else if lower.contains("esp32-s3") || lower.contains("esp32s3") {
            "board-esp32-s3"
        } else if lower.contains("pico") || lower.contains("rp2040") {
            "board-pi-pico"
        } else if lower.contains("uno") || lower.contains("atmega328p") {
            "board-arduino-uno"
        } else {
            "board-esp32-c3"
        };
        return DetectedProject {
            part_type,
            firmware: ".pio/build/default/firmware.bin".to_string(),
            build_cmd: Some("pio run"),
        };
    }

    if let Ok(cargo) = fs::read_to_string(dir.join("Cargo.toml")) {
        let lower = cargo.to_lowercase();
        let part_type = if lower.contains("esp32c6") {
            "board-esp32-c6"
        } else if lower.contains("rp2040") || lower.contains("rp-pico") {
            "board-pi-pico"
        } else if lower.contains("ch32v003") {
            "board-ch32v003"
        } else {
            "board-esp32-c3"
        };
        return DetectedProject {
            part_type,
            firmware: "target/riscv32imc-unknown-none-elf/release/firmware.elf".to_string(),
            build_cmd: Some("cargo build --release"),
        };
    }

    if dir.join("sdkconfig").exists() || dir.join("CMakeLists.txt").exists() {
        return DetectedProject {
            part_type: "board-esp32-c3",
            firmware: "build/firmware.bin".to_string(),
            build_cmd: Some("idf.py build"),
        };
    }

    DetectedProject {
        part_type: "board-esp32-c3",
        firmware: "firmware/app.bin".to_string(),
        build_cmd: None,
    }
}

/// Writes `litz.toml`, `diagram.json`, and `.github/workflows/litz.yml` inside `dir`
/// without overwriting existing files unless `force` is true.
pub fn scaffold(dir: &Path, force: bool) -> Result<Vec<String>, String> {
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let detected = detect(dir);
    let mut created = Vec::new();

    let toml_path = dir.join("litz.toml");
    if force || !toml_path.exists() {
        let build_block = match detected.build_cmd {
            Some(cmd) => format!("\n[build]\ncommand = \"{cmd}\"\n"),
            None => String::new(),
        };
        let toml = format!(
            "[project]\ndiagram = \"diagram.json\"\n\n[sim]\nfirmware = \"{}\"\n{build_block}\n[[test]]\nname = \"boot\"\ntimeout = \"2s\"\nexpect = \"ready\"\n",
            detected.firmware
        );
        fs::write(&toml_path, toml).map_err(|e| format!("{}: {e}", toml_path.display()))?;
        created.push("litz.toml".to_string());
    }

    let diagram_path = dir.join("diagram.json");
    if force || !diagram_path.exists() {
        let diagram = format!(
            "{{\n  \"version\": 1,\n  \"author\": \"Litz\",\n  \"parts\": [\n    {{ \"type\": \"{}\", \"id\": \"mcu\", \"top\": 0, \"left\": 0, \"attrs\": {{}} }}\n  ],\n  \"connections\": []\n}}\n",
            detected.part_type
        );
        fs::write(&diagram_path, diagram)
            .map_err(|e| format!("{}: {e}", diagram_path.display()))?;
        created.push("diagram.json".to_string());
    }

    let wf_dir = dir.join(".github").join("workflows");
    let wf_path = wf_dir.join("litz.yml");
    if force || !wf_path.exists() {
        fs::create_dir_all(&wf_dir).map_err(|e| format!("{}: {e}", wf_dir.display()))?;
        let wf = "name: Litz Simulation\non: [push, pull_request]\njobs:\n  sim:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - uses: dtolnay/rust-toolchain@stable\n      - run: cargo install litz-cli\n      - run: litz test --vcd trace.vcd\n      - uses: actions/upload-artifact@v4\n        if: always()\n        with:\n          name: litz-traces\n          path: trace.vcd\n";
        fs::write(&wf_path, wf).map_err(|e| format!("{}: {e}", wf_path.display()))?;
        created.push(".github/workflows/litz.yml".to_string());
    }

    Ok(created)
}
