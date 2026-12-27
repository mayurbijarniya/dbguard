//! Checks MongoDB requests, which are JSON instead of SQL. Like the SQL
//! checker, it blocks everything it does not recognise.

use serde_json::{Map, Value};

use crate::{
    Error, Result,
    check::{Checked, Kind},
};

#[derive(Debug, Clone)]
pub struct Request {
    pub collection: String,
    /// False for `updateOne` and `deleteOne`, which must match one document.
    pub many: bool,
    pub filter: Value,
    pub update: Value,
    pub documents: Vec<Value>,
    pub sort: Value,
}

/// JSON's way to write MongoDB's own types, such as `{"$oid": "..."}`.
const TYPES: &[&str] = &[
    "$oid",
    "$date",
    "$numberInt",
    "$numberLong",
    "$numberDouble",
    "$numberDecimal",
    "$binary",
    "$uuid",
    "$regularExpression",
];
const FILTER: &[&str] = &[
    "$eq",
    "$ne",
    "$gt",
    "$gte",
    "$lt",
    "$lte",
    "$in",
    "$nin",
    "$and",
    "$or",
    "$nor",
    "$not",
    "$exists",
    "$type",
    "$all",
    "$elemMatch",
    "$size",
    "$mod",
    "$regex",
    "$options",
];
const UPDATE: &[&str] = &[
    "$set",
    "$unset",
    "$inc",
    "$mul",
    "$min",
    "$max",
    "$rename",
    "$push",
    "$addToSet",
    "$pop",
    "$pull",
    "$pullAll",
    "$bit",
];
const LIST: &[&str] = &["$each", "$slice", "$sort", "$position"];

fn blocked<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Blocked(message.into()))
}

/// Refuses every `$` word that is neither a type nor in `allowed`.
fn walk(value: &Value, allowed: &[&str]) -> Result<()> {
    match value {
        Value::Object(map) => map.iter().try_for_each(|(key, inner)| {
            let known = TYPES.contains(&key.as_str()) || allowed.contains(&key.as_str());
            if key.starts_with('$') && !known {
                return blocked(format!("{key} is not allowed here."));
            }
            walk(inner, allowed)
        }),
        Value::Array(list) => list.iter().try_for_each(|v| walk(v, allowed)),
        _ => Ok(()),
    }
}

fn check_update(update: &Value) -> Result<Vec<String>> {
    let Value::Object(update) = update else {
        return blocked("\"update\" must be an object such as {\"$set\": {\"active\": true}}.");
    };
    if update.is_empty() {
        return blocked("\"update\" is empty.");
    }
    let mut fields = Vec::new();
    for (operator, change) in update {
        if operator == "$currentDate" {
            return blocked("Use $set with an exact date instead of $currentDate.");
        }
        if !UPDATE.contains(&operator.as_str()) {
            return blocked(format!("{operator} is not allowed in \"update\"."));
        }
        let Value::Object(change) = change else {
            return blocked(format!("{operator} needs an object with fields."));
        };
        let inner: &[&str] = match operator.as_str() {
            "$push" | "$addToSet" => LIST,
            "$pull" => FILTER,
            _ => &[],
        };
        for (field, value) in change {
            if field.starts_with('$') {
                return blocked(format!("{field} is not allowed here."));
            }
            walk(value, inner)?;
            fields.push(field.clone());
            if operator == "$rename"
                && let Some(new) = value.as_str()
            {
                fields.push(new.to_owned());
            }
        }
    }
    if fields.iter().any(|f| f == "_id" || f.starts_with("_id.")) {
        return blocked("Changing _id is not supported, because it identifies the document.");
    }
    Ok(fields)
}

/// Reads one request such as
/// `{"collection": "customers", "operation": "deleteMany", "filter": {"active": false}}`.
pub fn check(text: &str) -> Result<Checked> {
    if text.len() > 100_000 {
        return blocked("The request is longer than 100,000 characters.");
    }
    let mut parts: Map<String, Value> = serde_json::from_str(text).map_err(|e| {
        Error::Blocked(format!(
            "This is a MongoDB database, so send one JSON object with \"collection\", \
             \"operation\" and \"filter\". The JSON could not be read: {e}"
        ))
    })?;
    let mut word = |name: &str| match parts.remove(name) {
        Some(Value::String(text)) if !text.is_empty() => Ok(text),
        _ => blocked(format!("\"{name}\" is missing.")),
    };
    let collection = word("collection")?;
    let operation = word("operation")?;
    if collection.starts_with("system.") || collection.contains(['$', '\0']) {
        return blocked("This collection cannot be used.");
    }
    let (kind, many, needed): (_, _, &[&str]) = match operation.as_str() {
        "find" => (Kind::Select, true, &[]),
        "insertOne" => (Kind::Insert, false, &["document"]),
        "insertMany" => (Kind::Insert, true, &["documents"]),
        "updateOne" => (Kind::Update, false, &["filter", "update"]),
        "updateMany" => (Kind::Update, true, &["filter", "update"]),
        "deleteOne" => (Kind::Delete, false, &["filter"]),
        "deleteMany" => (Kind::Delete, true, &["filter"]),
        _ => {
            return blocked(format!(
                "{operation} is not allowed. Use find, insertOne, insertMany, updateOne, \
                 updateMany, deleteOne or deleteMany."
            ));
        }
    };
    if let Some(name) = needed.iter().find(|n| !parts.contains_key(**n)) {
        return blocked(format!("\"{name}\" is missing."));
    }
    let optional: &[&str] = if kind == Kind::Select {
        &["filter", "sort"]
    } else {
        &[]
    };
    if let Some(name) = parts
        .keys()
        .find(|k| !needed.contains(&k.as_str()) && !optional.contains(&k.as_str()))
    {
        return blocked(format!("\"{name}\" is not supported with {operation}."));
    }

    let mut object = |name: &str| match parts.remove(name) {
        None => Ok(Value::Object(Map::new())),
        Some(value @ Value::Object(_)) => Ok(value),
        Some(_) => blocked(format!("\"{name}\" must be an object.")),
    };
    let filter = object("filter")?;
    walk(&filter, FILTER)?;
    let sort = object("sort")?;
    walk(&sort, &[])?;
    let update = parts.remove("update").unwrap_or_default();
    let assigned = if kind == Kind::Update {
        check_update(&update)?
    } else {
        Vec::new()
    };
    let documents = match (parts.remove("document"), parts.remove("documents")) {
        (Some(one), _) => vec![one],
        (_, Some(Value::Array(list))) if !list.is_empty() => list,
        (_, Some(_)) => return blocked("\"documents\" must be a list with documents."),
        _ => Vec::new(),
    };
    for document in &documents {
        if !document.is_object() {
            return blocked("Each document must be an object.");
        }
        walk(document, &[])?;
    }
    let request = Request {
        collection,
        many,
        filter,
        update,
        documents,
        sort,
    };
    Ok(Checked::from_document(text, kind, assigned, request))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_known_requests() {
        for (text, kind) in [
            (r#"{"collection":"c","operation":"find"}"#, Kind::Select),
            (
                r#"{"collection":"c","operation":"deleteMany","filter":{"active":false}}"#,
                Kind::Delete,
            ),
            (
                r#"{"collection":"c","operation":"updateOne","filter":{"_id":{"$oid":"64b7f0c2a1b2c3d4e5f60718"}},"update":{"$set":{"a.b":1},"$push":{"l":{"$each":[1]}}}}"#,
                Kind::Update,
            ),
            (
                r#"{"collection":"c","operation":"insertMany","documents":[{"a":{"$date":"2026-01-01T00:00:00Z"}}]}"#,
                Kind::Insert,
            ),
        ] {
            let checked = check(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            assert_eq!(checked.kind(), kind);
            assert_eq!(checked.table().as_deref(), Some("c"));
        }
    }

    #[test]
    fn keeps_the_order_of_fields() {
        let checked =
            check(r#"{"collection":"c","operation":"insertOne","document":{"z":1,"a":2}}"#)
                .unwrap();
        let document = &checked.request().unwrap().documents[0];
        assert_eq!(document.to_string(), r#"{"z":1,"a":2}"#);
    }

    #[test]
    fn blocks_everything_else() {
        for text in [
            "",
            "DELETE FROM c",
            "[]",
            r#"{"collection":"c","operation":"drop"}"#,
            r#"{"collection":"c","operation":"aggregate","pipeline":[{"$out":"x"}]}"#,
            r#"{"collection":"c","operation":"deleteMany"}"#,
            r#"{"collection":"system.users","operation":"deleteMany","filter":{}}"#,
            r#"{"collection":"c","operation":"deleteMany","filter":{"$where":"sleep(1)"}}"#,
            r#"{"collection":"c","operation":"find","filter":{"$expr":{"$function":{}}}}"#,
            r#"{"collection":"c","operation":"find","filter":{"a":{"$not":{"$where":"1"}}}}"#,
            r#"{"collection":"c","operation":"updateMany","filter":{},"update":{"a":1}}"#,
            r#"{"collection":"c","operation":"updateMany","filter":{},"update":[{"$set":{"a":1}}]}"#,
            r#"{"collection":"c","operation":"updateMany","filter":{},"update":{"$set":{"_id":1}}}"#,
            r#"{"collection":"c","operation":"updateMany","filter":{},"update":{"$rename":{"a":"_id"}}}"#,
            r#"{"collection":"c","operation":"updateMany","filter":{},"update":{"$currentDate":{"a":true}}}"#,
            r#"{"collection":"c","operation":"updateMany","filter":{},"update":{"$set":{"a":1}},"upsert":true}"#,
            r#"{"collection":"c","operation":"insertOne","document":{"$set":{"a":1}}}"#,
            r#"{"collection":"c","operation":"insertMany","documents":[]}"#,
        ] {
            assert!(
                matches!(check(text), Err(Error::Blocked(_))),
                "allowed: {text}"
            );
        }
    }
}
