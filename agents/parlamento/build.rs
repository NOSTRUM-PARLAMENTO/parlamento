use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=baml_src/generators.baml");
    println!("cargo:rerun-if-changed=baml_src/parlamento.baml");
    println!("cargo:rerun-if-changed=baml_src/catalog.baml");
    println!("cargo:rerun-if-changed=baml_src/cervantes.baml");

    let cli_path = if cfg!(windows) {
        Path::new("node_modules\\.bin\\baml-cli.cmd")
    } else {
        Path::new("node_modules/.bin/baml-cli")
    };

    if cli_path.exists() {
        let status = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "node_modules\\.bin\\baml-cli.cmd", "generate"])
                .status()
        } else {
            std::process::Command::new(cli_path).arg("generate").status()
        };
        if !status.map(|code| code.success()).unwrap_or(false) {
            panic!("baml-cli generate failed. Run npm ci in agents/parlamento.");
        }
        return;
    }

    if Path::new("src/baml_client/mod.rs").is_file() {
        println!(
            "cargo:warning=baml-cli not found; using pregenerated src/baml_client"
        );
        return;
    }

    panic!(
        "Neither node_modules/.bin/baml-cli nor pregenerated src/baml_client/mod.rs was found. \
         Run `npm ci --prefix agents/parlamento` to generate the BAML client."
    );
}
