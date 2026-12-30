mod support;

use std::collections::BTreeMap;

use reed_compiler::ast::{FieldDefinition, InputValueDefinition};
use reed_compiler::schema::{ExtendedType, Schema};
use serde_json::Value;

const PUBLISHED: &str = include_str!("../../../schema/finds.graphqls");
const INTROSPECTION: &str = "{ __schema { types { name kind
    fields { name args { ...Input } type { ...Type } } inputFields { ...Input } enumValues { name } interfaces { name } } } }
    fragment Input on __InputValue { name type { ...Type } defaultValue }
    fragment Type on __Type { kind name ofType { kind name ofType { kind name ofType { kind name } } } }";

type Types = BTreeMap<String, (&'static str, Vec<String>)>;

fn published_input(value: &InputValueDefinition) -> String {
    let default = value.default_value.as_ref().map(|default| format!(" = {default}")).unwrap_or_default();
    format!("{}: {}{default}", value.name, value.ty)
}

fn published_field(field: &FieldDefinition) -> String {
    let arguments: Vec<_> = field.arguments.iter().map(|argument| published_input(argument)).collect();
    format!("{}({}): {}", field.name, arguments.join(", "), field.ty)
}

fn published() -> Types {
    let schema = Schema::parse_and_validate(PUBLISHED, "finds.graphqls").unwrap();
    let own_types = schema.types.iter().filter(|(_, definition)| !definition.is_built_in());
    own_types
        .map(|(name, definition)| {
            let (kind, mut members) = match definition {
                ExtendedType::Scalar(_) => ("SCALAR", Vec::new()),
                ExtendedType::Object(object) => {
                    let interfaces = object.implements_interfaces.iter().map(|name| format!("implements {name}"));
                    let fields = object.fields.values().map(|field| published_field(field));
                    ("OBJECT", fields.chain(interfaces).collect())
                }
                ExtendedType::Interface(interface) => {
                    ("INTERFACE", interface.fields.values().map(|field| published_field(field)).collect())
                }
                ExtendedType::Union(_) => panic!("no unions are published"),
                ExtendedType::Enum(values) => ("ENUM", values.values.keys().map(ToString::to_string).collect()),
                ExtendedType::InputObject(input) => {
                    ("INPUT_OBJECT", input.fields.values().map(|field| published_input(field)).collect())
                }
            };
            members.sort();
            (name.to_string(), (kind, members))
        })
        .collect()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn served_type(reference: &Value) -> String {
    match text(&reference["kind"]) {
        "NON_NULL" => format!("{}!", served_type(&reference["ofType"])),
        "LIST" => format!("[{}]", served_type(&reference["ofType"])),
        _ => text(&reference["name"]).to_owned(),
    }
}

fn served_input(value: &Value) -> String {
    let default = value["defaultValue"].as_str().map(|default| format!(" = {default}")).unwrap_or_default();
    format!("{}: {}{default}", text(&value["name"]), served_type(&value["type"]))
}

fn served_members(definition: &Value) -> Vec<String> {
    let fields = items(&definition["fields"]).map(|field| {
        let arguments: Vec<_> = items(&field["args"]).map(served_input).collect();
        format!("{}({}): {}", text(&field["name"]), arguments.join(", "), served_type(&field["type"]))
    });
    let interfaces = items(&definition["interfaces"]).map(|name| format!("implements {}", text(&name["name"])));
    let values = items(&definition["enumValues"]).map(|value| text(&value["name"]).to_owned());
    let mut members: Vec<_> =
        fields.chain(interfaces).chain(values).chain(items(&definition["inputFields"]).map(served_input)).collect();
    members.sort();
    members
}

#[tokio::test]
async fn introspection_describes_exactly_the_published_schema() {
    let published = published();
    assert!(published.contains_key("Query") && published.contains_key("Mutation"));
    let response = support::Harness::new().execute(INTROSPECTION, None).await;
    assert_eq!(response["errors"], Value::Null, "{response}");
    let mut served = BTreeMap::new();
    for definition in items(&response["data"]["__schema"]["types"]) {
        let name = text(&definition["name"]);
        if !name.starts_with("__") && !["Boolean", "Float", "ID", "Int", "String"].contains(&name) {
            served.insert(name.to_owned(), (text(&definition["kind"]), served_members(definition)));
        }
    }
    for name in published.keys().chain(served.keys()) {
        assert_eq!(served.get(name), published.get(name), "{name}");
    }
}
