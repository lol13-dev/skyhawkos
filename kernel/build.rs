use std::env;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(
        env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"),
    );

    let linker_script = manifest_dir.join("linker-x86_64.ld");
    println!("cargo:rerun-if-changed={}", linker_script.display());
    println!("cargo:rustc-link-arg=-T{}", linker_script.display());

    // Static higher-half ELF without host PIE/relro interference
    println!("cargo:rustc-link-arg=-nostdlib");
    println!("cargo:rustc-link-arg=-zmax-page-size=0x1000");

    // Track 10% freestanding C++23 hardware shim sources
    let ffi_dir = manifest_dir.join("src").join("ffi_cpp");
    let header = ffi_dir.join("hardware_shim.hpp");
    let msr_cpp = ffi_dir.join("msr_voltageshift.cpp");
    let tramp_cpp = ffi_dir.join("cpu_trampoline.cpp");

    println!("cargo:rerun-if-changed={}", header.display());
    println!("cargo:rerun-if-changed={}", msr_cpp.display());
    println!("cargo:rerun-if-changed={}", tramp_cpp.display());

    cc::Build::new()
        .cpp(true)
        .cpp_link_stdlib(None) // Strictly freestanding: never link libstdc++ / libc++
        .file(&msr_cpp)
        .file(&tramp_cpp)
        .include(&ffi_dir)
        .flag("-std=c++23")
        .flag("-ffreestanding")
        .flag("-fno-exceptions")
        .flag("-fno-rtti")
        .flag("-fno-stack-protector")
        .flag("-fno-pic")
        .flag("-mno-red-zone")
        .flag("-mcmodel=kernel")
        .flag("-mno-mmx")
        .flag("-mno-sse")
        .flag("-mno-sse2")
        .flag("-Wall")
        .flag("-Wextra")
        .flag("-Werror")
        .opt_level(2)
        .compile("skyhawk_ffi_cpp");
}
