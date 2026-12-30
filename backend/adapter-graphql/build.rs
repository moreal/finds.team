use std::error::Error;
use std::path::Path;
use std::{env, fs};

use reed_compiler::Schema;

const SCHEMA: &str = "../../schema/finds.graphqls";

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo::rerun-if-changed={SCHEMA}");
    let schema = Schema::parse_and_validate(fs::read_to_string(SCHEMA)?, SCHEMA).map_err(|error| error.to_string())?;
    let contracts = necrassrs_build::codegen::generate(&schema)?;
    fs::write(Path::new(&env::var("OUT_DIR")?).join("graphql.rs"), contracts)?;
    Ok(())
}
