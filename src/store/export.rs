use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

use serde::Serialize;

use super::{Store, StoreError};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExportReport {
    pub propositions: usize,
    pub chains: usize,
    pub sessions: usize,
}

pub fn export_all(store: &Store, out_dir: &Path) -> Result<ExportReport, StoreError> {
    fs::create_dir_all(out_dir)?;

    let propositions = store.list_propositions()?;
    let chains = store.list_chains()?;
    let sessions = store.list_sessions()?;

    {
        let mut w = BufWriter::new(File::create(out_dir.join("propositions.jsonl"))?);
        for p in &propositions {
            serde_json::to_writer(&mut w, p)?;
            w.write_all(b"\n")?;
        }
        w.flush()?;
    }

    {
        let mut w = BufWriter::new(File::create(out_dir.join("chains.jsonl"))?);
        for c in &chains {
            serde_json::to_writer(&mut w, c)?;
            w.write_all(b"\n")?;
        }
        w.flush()?;
    }

    {
        let mut w = BufWriter::new(File::create(out_dir.join("sessions.json"))?);
        serde_json::to_writer_pretty(&mut w, &sessions)?;
        w.write_all(b"\n")?;
        w.flush()?;
    }

    Ok(ExportReport {
        propositions: propositions.len(),
        chains: chains.len(),
        sessions: sessions.len(),
    })
}
