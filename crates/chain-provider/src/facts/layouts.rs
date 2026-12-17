//! The backend's copies of contract types against the pinned bundles' own
//! type metadata. A copy keeps the contract's field names in order, and
//! decodes exactly each value encoded from the metadata: one value per variant
//! position, so every variant of every enum is built at least once.
//!
//! Not covered: what a plain number means. The `kind` byte of a reason is a
//! `u8` in the contract, so only the fork and end-to-end runs check that the
//! numbers it emits match `DomainEventKind`.
use super::*;
use crate::project_storage::ProjectRecord;
use serde_json::Value;

type Types = BTreeMap<u64, Value>;
type Outcome = std::result::Result<(), String>;

fn bundle(name: &str) -> std::result::Result<Types, String> {
    let path = format!(
        "{}/../../bundles/{name}.contract",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    let json: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    json["types"]
        .as_array()
        .ok_or("no types")?
        .iter()
        .map(|t| Ok((t["id"].as_u64().ok_or("no id")?, t["type"].clone())))
        .collect()
}

fn named(types: &Types, path: &str) -> std::result::Result<u64, String> {
    types
        .iter()
        .find(|(_, t)| {
            t["path"].as_array().is_some_and(|p| {
                p.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("::")
                    == path
            })
        })
        .map(|(id, _)| *id)
        .ok_or_else(|| format!("{path} is not in the bundle"))
}

/// A value of type `id`: one in every number, one element in every sequence,
/// and in every enum its variant at position `pass`, or its last.
fn sample(types: &Types, id: u64, pass: usize, depth: u8, out: &mut Vec<u8>) -> Outcome {
    if depth > 32 {
        return Err("types nest too deep".into());
    }
    let def = &types.get(&id).ok_or(format!("no type {id}"))?["def"];
    let each = |fields: &Value, out: &mut Vec<u8>| -> Outcome {
        for field in fields.as_array().into_iter().flatten() {
            let ty = field["type"]
                .as_u64()
                .or_else(|| field.as_u64())
                .ok_or("no field type")?;
            sample(types, ty, pass, depth + 1, out)?;
        }
        Ok(())
    };
    if let Some(composite) = def.get("composite") {
        each(&composite["fields"], out)
    } else if let Some(variant) = def.get("variant") {
        let mut variants: Vec<&Value> = variant["variants"]
            .as_array()
            .ok_or("no variants")?
            .iter()
            .collect();
        variants.sort_by_key(|v| v["index"].as_u64());
        let chosen = variants
            .get(pass.min(variants.len().saturating_sub(1)))
            .ok_or("an enum without variants")?;
        out.push(
            u8::try_from(chosen["index"].as_u64().ok_or("no index")?).map_err(|e| e.to_string())?,
        );
        each(&chosen["fields"], out)
    } else if let Some(sequence) = def.get("sequence") {
        out.push(4); // one element
        sample(
            types,
            sequence["type"].as_u64().ok_or("no element")?,
            pass,
            depth + 1,
            out,
        )
    } else if let Some(array) = def.get("array") {
        for _ in 0..array["len"].as_u64().ok_or("no length")? {
            sample(
                types,
                array["type"].as_u64().ok_or("no element")?,
                pass,
                depth + 1,
                out,
            )?;
        }
        Ok(())
    } else if let Some(tuple) = def.get("tuple") {
        each(tuple, out)
    } else if def.get("compact").is_some() {
        out.push(0);
        Ok(())
    } else {
        let width = match def["primitive"]
            .as_str()
            .ok_or(format!("unknown type {def}"))?
        {
            "bool" | "u8" | "i8" => 1,
            "u16" | "i16" => 2,
            "u32" | "i32" | "char" => 4,
            "u64" | "i64" => 8,
            "u128" | "i128" => 16,
            "str" => {
                out.push(0);
                return Ok(());
            }
            other => return Err(format!("unknown primitive {other}")),
        };
        // Little-endian 1, so values such as ISO weeks stay valid.
        out.push(1);
        out.extend(std::iter::repeat_n(0, width - 1));
        Ok(())
    }
}

/// `T` decodes every sample of the contract type at `path`, and, when given,
/// its `fields` are the contract's in order.
fn matches<T: Decode>(bundle_name: &str, path: &str, fields: Option<&[&str]>) -> Outcome {
    let types = bundle(bundle_name)?;
    let id = named(&types, path)?;
    if let Some(fields) = fields {
        let contract: Vec<&str> = types[&id]["def"]["composite"]["fields"]
            .as_array()
            .ok_or(format!("{path} is not a struct"))?
            .iter()
            .filter_map(|f| f["name"].as_str())
            .collect();
        if contract != fields {
            return Err(format!(
                "{path} has fields {contract:?}, the copy {fields:?}"
            ));
        }
    }
    let passes = types
        .values()
        .filter_map(|t| t["def"]["variant"]["variants"].as_array().map(Vec::len))
        .max()
        .unwrap_or(1);
    for pass in 0..passes {
        let mut bytes = Vec::new();
        sample(&types, id, pass, 0, &mut bytes)?;
        T::decode_all(&mut &bytes[..])
            .map_err(|e| format!("{path} (variant position {pass}) does not decode: {e}"))?;
    }
    Ok(())
}

#[test]
fn the_project_copies_match_the_pinned_contract() -> Outcome {
    use protocol::provider_core::ProjectCore;
    let project = "project";
    matches::<ProjectRecord>(
        project,
        "project::records::ProjectRecord",
        Some(ProjectRecord::FIELDS),
    )?;
    matches::<ProjectCore>(
        project,
        "project::types::ProjectCore",
        Some(ProjectCore::FIELDS),
    )?;
    // A tuple and a hand-written decoder: shapes only.
    matches::<Reason>(project, "project::types::ReasonRecord", None)?;
    matches::<Dispute>(project, "project::types::DisputeRecord", None)?;
    matches::<PaymentAsset>(
        project,
        "dao::assets::PaymentAsset",
        Some(&["asset", "minimum"]),
    )
}

#[test]
fn the_dao_copies_match_the_pinned_contract() -> Outcome {
    let dao = "dao";
    matches::<WorkerRecord>(
        dao,
        "dao::members::WorkerRecord",
        Some(WorkerRecord::FIELDS),
    )?;
    matches::<QualificationCounts>(
        dao,
        "dao::members::QualificationCounts",
        Some(QualificationCounts::FIELDS),
    )?;
    matches::<ProjectProposalRecord>(
        dao,
        "dao::projects::ProjectProposalRecord",
        Some(ProjectProposalRecord::FIELDS),
    )?;
    matches::<RequestRecord>(
        dao,
        "dao::catalog::RequestRecord",
        Some(RequestRecord::FIELDS),
    )?;
    matches::<PaymentAsset>(dao, "dao::assets::PaymentAsset", None)
}
