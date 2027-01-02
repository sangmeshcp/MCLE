#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use serde_json::{json, Map, Value as Json};

const SCHEMA: &str = r#"
schema { query: Query mutation: Mutation }
"A post"
type Post implements Node { id: ID! title: String! tags: [String!] author: Author at: AWSDateTime meta: AWSJSON }
interface Node { id: ID! }
type Author implements Node { id: ID! name: String @deprecated(reason: "no") }
union Thing = Post | Author
enum Order { ASC DESC }
input Filter { prefix: String = "a" limit: Int! }
type Query @aws_api_key { post(id: ID!): Post posts(order: Order = ASC, filter: Filter): [Post!]! things: [Thing] }
type Mutation { add(title: String!): Post! }
"#;

struct Fixed(Vec<(String, Json)>);

#[async_trait::async_trait]
impl Resolve for Fixed {
    async fn resolve(&mut self, r: FieldRequest<'_>) -> Option<Failure> {
        let value = match (r.parent_type, r.field.name.as_str()) {
            ("Query", "post") => {
                json!({"id": r.args["id"], "title": "t", "at": "2020-01-01T00:00:00Z",
                       "meta": {"a": 1}, "author": {"id": 7}})
            }
            ("Query", "posts") => {
                self.0.push(("posts".into(), json!(r.args)));
                self.0.push(("selected".into(), json!(r.selection_list)));
                json!([{"id": "1", "title": null}])
            }
            ("Query", "things") => json!([{"__typename": "Author", "id": "a"}, {"id": "x"}]),
            ("Mutation", "add") => {
                return Some(Failure {
                    value: Json::Null,
                    errors: vec![FieldError::new("boom", "Custom")],
                })
            }
            _ => return None,
        };
        Some(Failure {
            value,
            errors: vec![],
        })
    }
}

async fn run(query: &str, variables: Json) -> (Json, Vec<(String, Json)>) {
    let schema = Schema::parse(SCHEMA, &["AWSDateTime", "AWSJSON"]).unwrap();
    let doc = parse_document(query).unwrap();
    let mut r = Fixed(vec![]);
    let vars: Map<String, Json> = variables.as_object().cloned().unwrap_or_default();
    let out = execute(&schema, &doc, None, &vars, &mut r).await;
    (out.body(), r.0)
}

#[tokio::test]
async fn resolves_aliases_fragments_and_variables() {
    let q = "query($i: ID!, $no: Boolean = true) { one: post(id: $i) { ...p author { id name @skip(if: $no) } __typename } }
             fragment p on Node { id ... on Post { title at meta } }";
    let (out, _) = run(q, json!({"i": "9"})).await;
    assert_eq!(
        out,
        json!({"data": {"one": {"id": "9", "title": "t", "at": "2020-01-01T00:00:00Z",
            "meta": "{\"a\":1}", "author": {"id": "7"}, "__typename": "Post"}}})
    );
}

#[tokio::test]
async fn nulls_propagate_and_arguments_take_defaults() {
    let (out, seen) = run("{ posts(filter: {limit: 2}) { id title } }", json!({})).await;
    assert_eq!(out["data"], Json::Null);
    assert_eq!(out["errors"][0]["path"], json!(["posts", 0, "title"]));
    assert_eq!(
        seen[0].1,
        json!({"order": "ASC", "filter": {"prefix": "a", "limit": 2}})
    );
    assert_eq!(seen[1].1, json!(["id", "title"]));
}

#[tokio::test]
async fn abstract_types_need_a_typename() {
    let (out, _) = run("{ things { __typename ... on Author { id } } }", json!({})).await;
    assert_eq!(
        out["data"]["things"],
        json!([{"__typename": "Author", "id": "a"}, null])
    );
    assert_eq!(out["errors"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn resolver_errors_are_reported_once() {
    let (out, _) = run("mutation { add(title: \"x\") { id } }", json!({})).await;
    assert_eq!(out["data"], Json::Null);
    assert_eq!(out["errors"].as_array().unwrap().len(), 1);
    assert_eq!(out["errors"][0]["errorType"], "Custom");
}

#[tokio::test]
async fn refuses_invalid_requests() {
    for q in [
        "{ nope }",
        "{ post { id } }",
        "{ post(id: 1.5) { id } }",
        "{ post(id: 1) }",
        "{ post(id: 1) { id { x } } }",
        "query($a: String) { post(id: $a) { id } }",
        "{ posts(order: UP) { id } }",
        "{ posts(filter: {}) { id } }",
        "{ post(id: 1) { ...a } } fragment a on Post { ...a }",
        "{ post(id: 1) { ... on Author { id } } }",
        "subscription { x }",
    ] {
        let (out, _) = run(q, json!({})).await;
        assert_eq!(out["data"], Json::Null, "{q}");
        assert!(out["errors"][0]["message"].is_string(), "{q}");
    }
    assert!(parse_document("{ a(").is_err());
    assert!(parse_document(&"{a".repeat(200)).is_err());
}

#[tokio::test]
async fn introspects() {
    let q = "{ __schema { queryType { name } types { name } }
               __type(name: \"Post\") { kind interfaces { name } fields { name type { kind ofType { name } } } }
               d: __type(name: \"Author\") { fields { name } } }";
    let (out, _) = run(q, json!({})).await;
    assert!(out.get("errors").is_none(), "{out}");
    let d = &out["data"];
    assert_eq!(d["__schema"]["queryType"]["name"], "Query");
    assert_eq!(d["__type"]["interfaces"][0]["name"], "Node");
    assert_eq!(
        d["__type"]["fields"][0]["type"],
        json!({"kind": "NON_NULL", "ofType": {"name": "ID"}})
    );
    assert_eq!(d["d"]["fields"], json!([{"name": "id"}]));
}

#[test]
fn checks_schemas() {
    for bad in [
        "type A { a: String }",
        "type Query { a: Missing }",
        "type Query { a(x: Query): String }",
        "type Query implements Q { a: Int } type Q { a: Int }",
        "type Query { a: Int } type Query { b: Int }",
        "type Query { a: Int",
    ] {
        assert!(Schema::parse(bad, &[]).is_err(), "{bad}");
    }
    let t = parse_type_definition("\"d\" type T { a: Int }").unwrap();
    assert_eq!((t.name.as_str(), t.fields.len()), ("T", 1));
    assert!(parse_type_definition("type T { a: Int } type U { a: Int }").is_err());
}
