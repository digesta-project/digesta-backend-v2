//! The backend's copies of contract types against the pinned bundles' own
//! type metadata. Each type is encoded from the metadata twice, once with
//! every enum at its first variant and once at its last, and the backend copy
//! must decode both exactly.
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
/// and the first (or last) variant of every enum.
fn sample(types: &Types, id: u64, last: bool, depth: u8, out: &mut Vec<u8>) -> Outcome {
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
            sample(types, ty, last, depth + 1, out)?;
        }
        Ok(())
    };
    if let Some(composite) = def.get("composite") {
        each(&composite["fields"], out)
    } else if let Some(variant) = def.get("variant") {
        let variants = variant["variants"].as_array().ok_or("no variants")?;
        let chosen = variants
            .iter()
            .max_by_key(|v| {
                v["index"]
                    .as_u64()
                    .map(|i| if last { i } else { u64::MAX - i })
            })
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
            last,
            depth + 1,
            out,
        )
    } else if let Some(array) = def.get("array") {
        for _ in 0..array["len"].as_u64().ok_or("no length")? {
            sample(
                types,
                array["type"].as_u64().ok_or("no element")?,
                last,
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

fn matches<T: Decode>(bundle_name: &str, path: &str) -> Outcome {
    let types = bundle(bundle_name)?;
    let id = named(&types, path)?;
    for last in [false, true] {
        let mut bytes = Vec::new();
        sample(&types, id, last, 0, &mut bytes)?;
        T::decode_all(&mut &bytes[..])
            .map_err(|e| format!("{path} (last variants: {last}) does not decode: {e}"))?;
    }
    Ok(())
}

#[test]
fn the_project_copies_match_the_pinned_contract() -> Outcome {
    matches::<ProjectRecord>("project", "project::records::ProjectRecord")?;
    matches::<protocol::provider_core::ProjectCore>("project", "project::types::ProjectCore")?;
    matches::<Reason>("project", "project::types::ReasonRecord")?;
    matches::<Dispute>("project", "project::types::DisputeRecord")?;
    matches::<PaymentAsset>("project", "dao::assets::PaymentAsset")
}

#[test]
fn the_dao_copies_match_the_pinned_contract() -> Outcome {
    matches::<WorkerRecord>("dao", "dao::members::WorkerRecord")?;
    matches::<QualificationCounts>("dao", "dao::members::QualificationCounts")?;
    matches::<ProjectProposalRecord>("dao", "dao::projects::ProjectProposalRecord")?;
    matches::<RequestRecord>("dao", "dao::catalog::RequestRecord")?;
    matches::<PaymentAsset>("dao", "dao::assets::PaymentAsset")
}
