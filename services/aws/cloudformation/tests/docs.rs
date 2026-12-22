//! The documented list of resource types and properties is exactly what the code accepts.
//! `UPDATE_DOCS=1 cargo test -p mcle-svc-aws-cloudformation --test docs` rewrites it.

#![allow(clippy::unwrap_used)]

use mcle_svc_aws_cloudformation::types::{Kind, Prop, TYPES};
use std::fmt::Write;

const BEGIN: &str = "<!-- types -->\n";
const END: &str = "<!-- /types -->";

fn shape(kind: Kind) -> String {
    match kind {
        Kind::Struct(props) => format!("{{{}}}", names(props)),
        Kind::List(item) => format!("[{}]", shape(*item)),
        Kind::Enum(options) => format!(": {}", options.join("\\|")),
        _ => String::new(),
    }
}

fn names(props: &[Prop]) -> String {
    props
        .iter()
        .map(|p| format!("{}{}", p.name, shape(p.kind)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn table() -> String {
    let mut out = String::from("| Type | Properties | `Fn::GetAtt` |\n|---|---|---|\n");
    for t in TYPES {
        let properties: Vec<String> = t
            .props
            .iter()
            .map(|p| {
                let mut s = format!("`{}{}`", p.name, shape(p.kind));
                if p.required {
                    s.push_str(" (required)");
                }
                if p.replace {
                    s.push_str(" (replaces)");
                }
                s
            })
            .collect();
        let attributes: Vec<String> = t.attributes.iter().map(|a| format!("`{a}`")).collect();
        writeln!(
            out,
            "| `{}` | {} | {} |",
            t.name,
            properties.join(", "),
            attributes.join(", ")
        )
        .unwrap();
    }
    out.push_str(
        "| `AWS::CloudFormation::Stack` | `TemplateURL` (required), `Parameters`, `Tags[{Key, Value}]`, `TimeoutInMinutes` | `Outputs.*` |\n\
         | `AWS::CloudFormation::CustomResource`, `Custom::*` | `ServiceToken` (required) (replaces), `ServiceTimeout`, any | any `Data` member |\n\
         | `AWS::CDK::Metadata` | any (records nothing) | |\n",
    );
    out
}

#[test]
fn the_service_page_lists_what_is_supported() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../docs/services/cloudformation.md"
    );
    let page = std::fs::read_to_string(path).unwrap();
    let (head, rest) = page.split_once(BEGIN).unwrap();
    let (listed, tail) = rest.split_once(END).unwrap();
    let want = table();
    if std::env::var_os("UPDATE_DOCS").is_some() {
        std::fs::write(path, format!("{head}{BEGIN}{want}{END}{tail}")).unwrap();
    } else {
        assert_eq!(
            listed, want,
            "docs/services/cloudformation.md is out of date"
        );
    }
}
