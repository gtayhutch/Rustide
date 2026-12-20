#![forbid(unsafe_code)]
//! Demonstrate M4.1 with synthetic data. No files, containers or commands.

use rustide_editor::Document;
use rustide_editor::compose::{HealthCheck, Input};
use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    let mut doc = Document::new(concat!(
        "services:\n",
        "  worker:\n",
        "    depends_on:\n",
        "      db:\n",
        "        condition: service_started\n",
        "  db:\n",
        "    image: postgres\n",
    ));
    for step in 0..3 {
        let input = Input::new("compose.yaml", &doc.snapshot())?;
        let facts = input.analyze()?;
        let [edge] = facts.dependencies() else {
            return Err("Expected one dependency.".into());
        };
        let at = edge
            .condition_source()
            .ok_or("Missing condition location.")?;
        let condition = at.resolve(&input).ok_or("Stale evidence.")?;
        println!(
            "Revision {} · {} depends on {} · {} at line {}, bytes {:?}",
            input.source().revision(),
            edge.dependent(),
            edge.target(),
            condition,
            at.line(),
            at.range(),
        );
        for diagnostic in facts.diagnostics() {
            println!("  {}", diagnostic.issue());
        }
        if let Some(HealthCheck::Test(test)) = facts.service(edge.target()).map(|s| s.healthcheck())
        {
            println!(
                "  Test declared at line {}. Runtime health is unknown.",
                test.line()
            );
        }
        match step {
            0 => doc.replace(at.range(), "service_healthy")?,
            1 => {
                let end = doc.text().len();
                doc.replace(
                    end..end,
                    "    healthcheck:\n      test: [CMD, pg_isready]\n",
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}
