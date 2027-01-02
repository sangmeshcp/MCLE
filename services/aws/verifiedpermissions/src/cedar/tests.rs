use super::*;

fn uid(ty: &str, id: &str) -> Uid {
    Uid {
        ty: ty.into(),
        id: id.into(),
    }
}

fn world() -> (Request, Entities) {
    let attributes = |pairs: &[(&str, Value)]| {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    };
    let mut entities = Entities::new();
    entities.insert(
        uid("User", "alice"),
        Entity {
            attributes: attributes(&[("level", Value::Long(3))]),
            parents: [uid("Group", "eng")].into(),
        },
    );
    entities.insert(
        uid("Group", "eng"),
        Entity {
            parents: [uid("Group", "all")].into(),
            ..Default::default()
        },
    );
    entities.insert(
        uid("Doc", "plan"),
        Entity {
            attributes: attributes(&[("owner", Value::Entity(uid("User", "alice")))]),
            ..Default::default()
        },
    );
    let request = Request {
        principal: uid("User", "alice"),
        action: uid("Action", "read"),
        resource: uid("Doc", "plan"),
        context: Value::Record(attributes(&[("ip", Value::String("10.0.0.1".into()))])),
    };
    (request, entities)
}

fn decide(source: &str) -> (bool, usize) {
    let (request, entities) = world();
    let policies: Vec<(String, Policy)> = parse(source)
        .unwrap()
        .into_iter()
        .enumerate()
        .map(|(i, p)| (i.to_string(), p))
        .collect();
    let (_, allowed, errors) = authorize(&policies, &request, &entities);
    (allowed, errors.len())
}

fn when(condition: &str) -> (bool, usize) {
    decide(&format!(
        "permit(principal, action, resource) when {{ {condition} }};"
    ))
}

#[test]
fn scopes_follow_the_entity_hierarchy() {
    for allowed in [
        "permit(principal, action, resource);",
        r#"permit(principal in Group::"all", action == Action::"read", resource is Doc);"#,
        r#"permit(principal is User in Group::"eng", action in [Action::"read"], resource);"#,
    ] {
        assert_eq!(decide(allowed), (true, 0), "{allowed}");
    }
    assert!(!decide(r#"permit(principal == User::"bob", action, resource);"#).0);
    assert!(!decide("").0);
}

#[test]
fn forbid_outweighs_permit_and_an_error_takes_no_part() {
    assert!(!decide("permit(principal, action, resource); forbid(principal, action, resource);").0);
    assert_eq!(
        decide(
            "permit(principal, action, resource);
             forbid(principal, action, resource) when { context.missing };"
        ),
        (true, 1)
    );
}

#[test]
fn expressions() {
    for yes in [
        "resource.owner == principal",
        "principal.level * 2 - 1 >= 5",
        r#"principal has level && !(principal has "age")"#,
        r#"context.ip like "10.*.1" && "a*b" like "a\*b""#,
        r#"[1, 2].containsAll([2]) && [1].containsAny([1, 9]) && [].isEmpty()"#,
        r#"if 1 == "1" then false else principal in [Group::"all"]"#,
        r#"{a: 1}["a"] == {"a": 1}.a && -9223372036854775808 < 0"#,
        "false && context.missing || true",
    ] {
        assert_eq!(when(yes), (true, 0), "{yes}");
    }
    for error in [
        "principal.age > 1",
        "1 + true == 2",
        "9223372036854775807 + 1 > 0",
        r#"User::"ghost".level > 1"#,
        "principal.level",
    ] {
        assert_eq!(when(error), (false, 1), "{error}");
    }
    assert_eq!(
        decide("permit(principal, action, resource) unless { true };"),
        (false, 0)
    );
}

#[test]
fn a_template_is_linked_to_its_entities() {
    let (request, entities) = world();
    let template = parse("permit(principal == ?principal, action, resource in ?resource);")
        .unwrap()
        .remove(0);
    assert_eq!(template.slots(), (true, true));
    let linked = template.link(Some(&request.principal), Some(&request.resource));
    let (_, allowed, _) = authorize(&[("t".into(), linked)], &request, &entities);
    assert!(allowed);
}

#[test]
fn what_is_outside_the_subset_is_refused() {
    for source in [
        r#"permit(principal, action, resource) when { ip("10.0.0.1").isLoopback() };"#,
        r#"permit(principal, action, resource) when { context.d.lessThan(1) };"#,
        r#"permit(principal, action, resource) when { principal.hasTag("a") };"#,
        "permit(principal, action == ?action, resource);",
        "permit(principal, action, resource)",
        &format!(
            "permit(principal, action, resource) when {{ {}true }};",
            "(".repeat(5000)
        ),
        &format!(
            "permit(principal, action, resource) when {{ {}true }};",
            "!".repeat(5000)
        ),
    ] {
        assert!(parse(source).is_err(), "{source}");
    }
}
