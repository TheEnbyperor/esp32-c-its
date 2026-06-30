fn main() -> Result<(), Box<dyn std::error::Error>> {
    embuild::espidf::sysenv::output();
    use std::os::unix::ffi::OsStrExt;

    let idf_path = embuild::espidf::sysenv::idf_path()
        .or_else(|| std::env::var("IDF_PATH").ok())
        .expect("Could not determine ESP-IDF path");

    let (linker, compiler_name, ar_name) = match std::env::var("TARGET")?.as_ref() {
        "xtensa-esp32-none-elf" => {
            println!("cargo:rustc-link-arg-bins=-Tlinkall.x");
            (std::env::var("RUSTC_LINKER").unwrap_or("xtensa-esp32-elf-ld".to_string()), "xtensa-esp32-elf-gcc", "xtensa-esp32-elf-ar")
        }
        "xtensa-esp8266-none-elf" => {
            println!("cargo:rustc-link-arg-bins=-Tlinkall.x");
            (std::env::var("RUSTC_LINKER").unwrap_or("xtensa-lx106-elf-ld".to_string()), "xtensa-lx106-elf-gcc", "xtensa-lx106-elf-ar")
        }
        "riscv32imc-unknown-none-elf" | "riscv32imac-unknown-none-elf" => {
            (std::env::var("RUSTC_LINKER").unwrap_or("riscv32-esp-elf-ld".to_string()), "riscv32-esp-elf-gcc", "riscv32-esp-elf-ar")
        }
        target => {
            println!(
                "cargo:warning=Generating ESP IDF bindings for target '{}' it not supported.",
                target
            );
            return Ok(());
        }
    };

    let sysroot = std::process::Command::new(linker)
        .arg("--print-sysroot")
        .output()
        .map(|mut output| {
            output.stdout.pop();
            std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&output.stdout))
                .canonicalize()
                .expect("failed to canonicalize sysroot")
        })
        .expect("failed getting sysroot");

    let compiler = sysroot.join(format!("../bin/{}", compiler_name));
    let ar = sysroot.join(format!("../bin/{}", ar_name));

    std::process::Command::new(&compiler)
        .arg("-c")
        .arg("micro-ecc/uECC.c")
        .arg("-o")
        .arg("build/uECC.o")
        // .arg("-mlongcalls")
        .arg("-Ofast")
        .arg("-DuECC_SUPPORTS_secp160r1=0")
        .arg("-DuECC_SUPPORTS_secp192r1=0")
        .arg("-DuECC_SUPPORTS_secp224r1=0")
        .arg("-DuECC_SUPPORTS_secp256r1=1")
        .arg("-DuECC_SUPPORTS_secp256k1=0")
        .arg("-DuECC_SQUARE_FUNC=1")
        .arg("-DuECC_WORD_SIZE=4")
        .status()
        .expect("failed to compile micro-ecc");

    std::process::Command::new(&ar)
        .arg("rcs")
        .arg("build/libuECC.a")
        .arg("build/uECC.o")
        .status()
        .expect("failed to archive micro-ecc");

    println!("cargo:warning={}", idf_path);

    std::process::Command::new(&compiler)
        .arg("-c")
        .arg("80211/tx.c")
        .arg("-o")
        .arg("build/tx.o")
        .arg("-Ofast")
        .status()
        .expect("failed to compile custom TX");

    std::process::Command::new(&ar)
        .arg("rcs")
        .arg("build/libcustomtx.a")
        .arg("build/tx.o")
        .status()
        .expect("failed to archive custom TX");

    let micro_ecc_bindings = bindgen::Builder::default()
        .use_core()
        .default_enum_style(bindgen::EnumVariation::Rust {
            non_exhaustive: false,
        })
        .header("micro-ecc/uECC.h")
        .clang_arg("-D__bindgen")
        .clang_arg("-DuECC_SUPPORTS_secp160r1=0")
        .clang_arg("-DuECC_SUPPORTS_secp192r1=0")
        .clang_arg("-DuECC_SUPPORTS_secp224r1=0")
        .clang_arg("-DuECC_SUPPORTS_secp256r1=1")
        .clang_arg("-DuECC_SUPPORTS_secp256k1=0")
        .clang_arg("-DuECC_WORD_SIZE=4")
        .clang_arg("-DuECC_SQUARE_FUNC=1")
        .clang_args(&["-target", "riscv32-unknown-linux-gnu"])
        // .clang_args(&["-target", "xtensa"])
        .clang_args(&["-x", "c"]);

    let out_path = std::path::PathBuf::from(std::env::var("OUT_DIR")?);

    micro_ecc_bindings
        .generate()
        .expect("Failed to generate uECC bindings")
        .write_to_file(out_path.join("micro_ecc_bindings.rs"))?;

    println!("cargo:rustc-link-search=native=build");
    println!("cargo:rustc-link-lib=static=uECC");

    Ok(())
}
