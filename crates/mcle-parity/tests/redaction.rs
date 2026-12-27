//! Invented calls, and attempts to get secrets through them into a recording.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_parity::codec::{split_target, Message};
use mcle_parity::message::Exchange;
use mcle_parity::redact::{record, Recording};

const TIME: &str = "2026-01-02T03:04:05Z";
const AKID: &str = "AKIAZ3MHQ7EXAMPLE123";
const SIGNATURE: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
const SESSION: &str = "FwoGZXIvYXdzEBYaDHq0vUvTrF9yH8kWzCK1AbcDeFgHiJkLmNoPqRsTuV";
const PASSWORD: &str = "correct-horse-battery";
const RANDOM: &str = "d8Kq2Lm9Zx4Vb7Nc1Pw6Ty3RqJ5Hs0Gf";
/// Random, and in no header: only its own look gives it away.
const UNSEEN: &str = "Zr7Tq1Wm4Xs8Kd2Lp9Vb3Nc6Hy5Jf0Ga";

fn headers(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn call(
    host: &str,
    method: &str,
    target: &str,
    request: (&[(&str, &str)], &str),
    response: (u16, &[(&str, &str)], &str),
) -> Exchange {
    let (path, query) = split_target(target);
    Exchange {
        host: host.into(),
        at_ms: 0,
        request: Message {
            method: method.into(),
            path,
            query,
            headers: headers(request.0),
            body: request.1.into(),
            ..Message::default()
        },
        response: Message {
            status: response.0,
            headers: headers(response.1),
            body: response.2.into(),
            ..Message::default()
        },
    }
}

fn signed() -> Vec<(&'static str, String)> {
    vec![
        (
            "authorization",
            format!(
                "AWS4-HMAC-SHA256 Credential={AKID}/20260102/us-east-1/sqs/aws4_request, \
                 SignedHeaders=host, Signature={SIGNATURE}"
            ),
        ),
        ("x-amz-security-token", SESSION.to_string()),
        ("cookie", format!("session={RANDOM}")),
    ]
}

fn sqs(op: &str, request: &str, status: u16, response: &str) -> Exchange {
    let target = format!("AmazonSQS.{op}");
    let signed = signed();
    let mut h: Vec<(&str, &str)> = signed.iter().map(|(k, v)| (*k, v.as_str())).collect();
    h.push(("x-amz-target", &target));
    call(
        "sqs.us-east-1.amazonaws.com",
        "POST",
        "/",
        (&h, request),
        (status, &[("set-cookie", &format!("a={RANDOM}"))], response),
    )
}

fn text(r: &Recording) -> String {
    mcle_parity::scan::check(&r.fixture, &r.taint).expect("the scan passes");
    r.fixture.render()
}

fn assert_clean(recording: &str) {
    let private = [AKID, SIGNATURE, SESSION, PASSWORD, RANDOM, "123456789012"];
    for (i, value) in private.into_iter().enumerate() {
        assert!(!recording.contains(value), "number {i} in {recording}");
    }
}

#[test]
fn aws_json_keeps_modelled_members_only() {
    let url = "https://sqs.us-east-1.amazonaws.com/123456789012/parity-r1-q";
    let exchanges = [
        sqs(
            "CreateQueue",
            &format!(
                r#"{{"QueueName":"parity-r1-q","Attributes":{{"VisibilityTimeout":"30"}},
                    "Unmodelled":"{PASSWORD}"}}"#
            ),
            200,
            &format!(r#"{{"QueueUrl":"{url}","Debug":"{RANDOM}"}}"#),
        ),
        sqs(
            "GetQueueAttributes",
            &format!(r#"{{"QueueUrl":"{url}","AttributeNames":["All"]}}"#),
            200,
            r#"{"Attributes":{"QueueArn":"arn:aws:sqs:us-east-1:123456789012:parity-r1-q",
                "VisibilityTimeout":"30","CreatedTimestamp":"1767323045",
                "Policy":"{\"owner\":\"someone\"}"}}"#,
        ),
        sqs(
            "GetQueueUrl",
            r#"{"QueueName":"parity-r1-none"}"#,
            400,
            &format!(
                r#"{{"__type":"com.amazonaws.sqs#QueueDoesNotExist","message":"{PASSWORD} {RANDOM}"}}"#
            ),
        ),
    ];
    let r = record("aws", TIME, &exchanges);
    let out = text(&r);
    assert_clean(&out);
    let e = &r.fixture.entries;
    assert_eq!(e[0].op, "CreateQueue");
    assert_eq!(e[0].region.as_deref(), Some("us-east-1"));
    assert_eq!(e[0].request["Attributes"]["VisibilityTimeout"], "30");
    assert!(e[0].request.get("Unmodelled").is_none());
    assert!(e[0].response.get("Debug").is_none());
    assert_eq!(
        e[0].response["QueueUrl"],
        "<endpoint>/<account:1>/parity-r1-q"
    );
    assert_eq!(e[1].request["QueueUrl"], e[0].response["QueueUrl"]);
    let attributes = &e[1].response["Attributes"];
    assert_eq!(
        attributes["QueueArn"],
        "arn:aws:sqs:us-east-1:<account:1>:parity-r1-q"
    );
    assert_eq!(attributes["CreatedTimestamp"], "<time>");
    assert!(attributes["Policy"]
        .as_str()
        .unwrap()
        .starts_with("<value:"));
    assert_eq!(e[2].error.as_deref(), Some("QueueDoesNotExist"));
    assert!(!out.contains("message"));
}

#[test]
fn payloads_are_kept_only_as_sent() {
    let url = "https://sqs.us-east-1.amazonaws.com/123456789012/parity-r1-q";
    let exchanges = [
        sqs(
            "SendMessage",
            &format!(r#"{{"QueueUrl":"{url}","MessageBody":"hello there"}}"#),
            200,
            r#"{"MessageId":"0f8fad5b-d9cb-469f-a165-70867728950e",
                "MD5OfMessageBody":"5eb63bbbe01eeed093cb22bb8f5acdc3"}"#,
        ),
        sqs(
            "ReceiveMessage",
            &format!(r#"{{"QueueUrl":"{url}"}}"#),
            200,
            &format!(
                r#"{{"Messages":[{{"Body":"hello there","ReceiptHandle":"{RANDOM}+AQEB"}},
                    {{"Body":"someone else's message"}}]}}"#
            ),
        ),
        sqs(
            "DeleteMessage",
            &format!(r#"{{"QueueUrl":"{url}","ReceiptHandle":"{RANDOM}+AQEB"}}"#),
            200,
            "{}",
        ),
    ];
    let r = record("aws", TIME, &exchanges);
    assert_clean(&text(&r));
    let messages = &r.fixture.entries[1].response["Messages"];
    assert_eq!(messages[0]["Body"], "hello there");
    assert_eq!(messages[1]["Body"], "<secret>");
    assert_eq!(
        r.fixture.entries[2].request["ReceiptHandle"],
        messages[0]["ReceiptHandle"]
    );
}

#[test]
fn a_secret_in_a_sent_payload_refuses_the_file() {
    for body in [
        format!("token: {UNSEEN}"),
        "-----BEGIN PRIVATE KEY-----".into(),
        "password=hunter2".into(),
        "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
    ] {
        let request = serde_json::json!({"QueueUrl": "q", "MessageBody": body}).to_string();
        let r = record("aws", TIME, &[sqs("SendMessage", &request, 200, "{}")]);
        let error = mcle_parity::scan::check(&r.fixture, &r.taint).unwrap_err();
        assert!(
            error.contains("entry 1 (sqs SendMessage).request.MessageBody"),
            "{error}"
        );
        assert!(!error.contains(&body), "{error}");
    }
}

#[test]
fn a_secret_named_or_hidden_elsewhere_is_replaced() {
    let exchanges = [
        sqs(
            "CreateQueue",
            &format!(
                r#"{{"QueueName":"q","tags":{{"password":"hunter2","note":"{SIGNATURE}",
                    "copy":"see {SESSION}"}}}}"#
            ),
            200,
            "{}",
        ),
        sqs(
            "ListQueueTags",
            r#"{"QueueUrl":"q"}"#,
            200,
            &format!(r#"{{"Tags":{{"{AKID}":"x","other":"{SESSION}","p":"hunter2"}}}}"#),
        ),
    ];
    let r = record("aws", TIME, &exchanges);
    let out = text(&r);
    assert_clean(&out);
    assert!(!out.contains("hunter2"), "{out}");
}

#[test]
fn a_secret_in_another_encoding_is_replaced() {
    // `correct horse/battery`, too much like prose for the scan to notice.
    for copy in [
        "Y29ycmVjdCBob3JzZS9iYXR0ZXJ5",
        "correct%20horse%2Fbattery",
        "correct%20horse%2fbattery",
        "correct%2520horse%252Fbattery",
        "see correct horse/battery",
    ] {
        let exchanges = [sqs(
            "CreateQueue",
            &format!(
                r#"{{"QueueName":"q","tags":{{"password":"correct horse/battery","note":"{copy}"}}}}"#
            ),
            200,
            "{}",
        )];
        let out = text(&record("aws", TIME, &exchanges));
        assert!(!out.contains(copy), "{out}");
    }
}

#[test]
fn a_secret_in_a_map_key_is_not_named_in_the_refusal() {
    let request = serde_json::json!({"QueueName": "q", "tags": {UNSEEN: "x"}}).to_string();
    let r = record("aws", TIME, &[sqs("CreateQueue", &request, 200, "{}")]);
    let error = mcle_parity::scan::check(&r.fixture, &r.taint).unwrap_err();
    assert!(error.contains("request.tags.{key}"), "{error}");
    assert!(!error.contains(UNSEEN), "{error}");
}

#[test]
fn nothing_is_read_from_other_hosts_or_token_services() {
    let body = format!("client_secret={PASSWORD}");
    let answer = format!(r#"{{"access_token":"{RANDOM}"}}"#);
    let exchanges: Vec<Exchange> = [
        ("aws", "sts.amazonaws.com"),
        ("aws", "sts.us-east-1.amazonaws.com"),
        ("azure", "login.microsoftonline.com"),
        ("gcp", "oauth2.googleapis.com"),
        ("gcp", "metadata.google.internal"),
        ("ibm", "iam.cloud.ibm.com"),
        ("oci", "auth.us-ashburn-1.oraclecloud.com"),
        ("aws", "example.com"),
        ("aws", "sqs.us-east-1.amazonaws.com.evil.example"),
    ]
    .iter()
    .map(|(cloud, host)| {
        assert!(
            mcle_parity::model::for_host(cloud, host).is_none(),
            "{host}"
        );
        call(host, "POST", "/token", (&[], &body), (200, &[], &answer))
    })
    .collect();
    for cloud in ["aws", "azure", "gcp", "oci", "ibm"] {
        let r = record(cloud, TIME, &exchanges);
        assert!(r.fixture.entries.is_empty());
        assert_eq!(r.skipped as usize, exchanges.len());
    }
}

#[test]
fn aws_query_and_secret_members() {
    let form = |body: &str, response: &str| {
        call(
            "iam.amazonaws.com",
            "POST",
            "/",
            (
                &[(
                    "authorization",
                    &format!("AWS4-HMAC-SHA256 Credential={AKID}/20260102/us-east-1/iam/aws4_request, Signature={SIGNATURE}"),
                )],
                body,
            ),
            (200, &[], response),
        )
    };
    let exchanges = [
        form(
            "Action=CreateLoginProfile&Version=2010-05-08&UserName=parity-r1&Password=Sup3rS3cret%21x",
            "<CreateLoginProfileResponse><CreateLoginProfileResult><LoginProfile>\
             <UserName>parity-r1</UserName><CreateDate>2026-01-02T03:04:05Z</CreateDate>\
             </LoginProfile></CreateLoginProfileResult></CreateLoginProfileResponse>",
        ),
        form(
            "Action=CreateAccessKey&Version=2010-05-08&UserName=parity-r1",
            &format!(
                "<CreateAccessKeyResponse><CreateAccessKeyResult><AccessKey><UserName>parity-r1\
                 </UserName><AccessKeyId>{AKID}</AccessKeyId><Status>Active</Status>\
                 <SecretAccessKey>{RANDOM}</SecretAccessKey></AccessKey>\
                 </CreateAccessKeyResult></CreateAccessKeyResponse>"
            ),
        ),
        form(
            "Action=GetUser&Version=2010-05-08",
            "<GetUserResponse><GetUserResult><User><UserName>jane.doe@corp.example</UserName>\
             <UserId>AIDAJQABLZS4A3QDU576Q</UserId>\
             <Arn>arn:aws:iam::123456789012:user/staff/jane</Arn><Path>/staff/</Path>\
             <CreateDate>2020-01-01T00:00:00Z</CreateDate></User></GetUserResult></GetUserResponse>",
        ),
    ];
    let r = record("aws", TIME, &exchanges);
    let out = text(&r);
    assert_clean(&out);
    for private in ["Sup3rS3cret", "jane", "corp.example", "AIDAJQ", "staff"] {
        assert!(!out.contains(private), "{private} in {out}");
    }
    let e = &r.fixture.entries;
    assert_eq!(e[0].request["Password"], "<secret>");
    assert_eq!(e[0].request["UserName"], "parity-r1");
    let key = &e[1].response["AccessKey"];
    assert_eq!(key["AccessKeyId"], "<secret>");
    assert_eq!(key["SecretAccessKey"], "<secret>");
    assert_eq!(key["Status"], "Active");
}

#[test]
fn rest_xml_takes_nothing_from_the_url_that_is_not_a_member() {
    let query = format!(
        "/parity-r1-b/a%20key?x-id=PutObject&X-Amz-Signature={SIGNATURE}\
         &X-Amz-Credential={AKID}%2Fx&X-Amz-Security-Token={SESSION}&junk={RANDOM}"
    );
    let exchanges = [
        call(
            "s3.us-east-1.amazonaws.com",
            "PUT",
            &query,
            (
                &[
                    ("x-amz-meta-note", "mine"),
                    ("x-unknown-header", RANDOM),
                    ("content-type", "text/plain"),
                ],
                "object body",
            ),
            (
                200,
                &[
                    ("etag", "\"5eb63bbbe01eeed093cb22bb8f5acdc3\""),
                    ("x-amz-id-2", RANDOM),
                ],
                "",
            ),
        ),
        call(
            "parity-r1-b.s3.us-east-1.amazonaws.com",
            "GET",
            "/?list-type=2",
            (&[], ""),
            (
                200,
                &[],
                "<ListBucketResult><Name>parity-r1-b</Name><Contents><Key>a key</Key>\
                 <Owner><ID>75aa57f09aa0c8caeab4f8c24e99d10f8e7faeebf76c078efc7c6caea54ba06a</ID>\
                 <DisplayName>Jane Doe</DisplayName></Owner></Contents>\
                 <Contents><Key>payroll/2025.csv</Key></Contents></ListBucketResult>",
            ),
        ),
    ];
    let r = record("aws", TIME, &exchanges);
    let out = text(&r);
    assert_clean(&out);
    for private in ["Jane", "payroll", "75aa57f0", "junk", "x-unknown-header"] {
        assert!(!out.contains(private), "{private} in {out}");
    }
    let e = &r.fixture.entries;
    assert_eq!(e[0].op, "PutObject");
    assert_eq!(e[0].request["Bucket"], "parity-r1-b");
    assert_eq!(e[0].request["Key"], "a key");
    assert_eq!(e[0].request["Body"], "object body");
    assert_eq!(e[1].op, "ListObjectsV2");
    assert_eq!(e[1].request["Bucket"], "parity-r1-b");
    assert_eq!(e[1].response["Contents"][0]["Key"], "a key");
}

#[test]
fn azure_secret_values_and_vault_names() {
    let exchanges = [call(
        "acme-prod-vault.vault.azure.net",
        "PUT",
        "/secrets/parity-r1?api-version=7.5",
        (
            &[("authorization", &format!("Bearer {RANDOM}{SESSION}"))],
            &format!(r#"{{"value":"{PASSWORD}","contentType":"text/plain"}}"#),
        ),
        (
            200,
            &[],
            &format!(
                r#"{{"value":"{PASSWORD}","contentType":"text/plain",
                    "id":"https://acme-prod-vault.vault.azure.net/secrets/parity-r1/0123456789abcdef0123456789abcdef",
                    "attributes":{{"enabled":true,"created":1767323045,"recoveryLevel":"Recoverable+Purgeable"}}}}"#
            ),
        ),
    )];
    let r = record("azure", TIME, &exchanges);
    let out = text(&r);
    assert_clean(&out);
    assert!(!out.contains("acme"), "{out}");
    let e = &r.fixture.entries[0];
    assert_eq!(e.op, "SetSecret");
    assert_eq!(e.api_version.as_deref(), Some("7.5"));
    assert_eq!(e.host["vault"], "<name:1>");
    assert_eq!(e.request["body"]["value"], "<secret>");
    assert_eq!(e.response["value"], "<secret>");
    assert_eq!(e.response["id"], "<endpoint>/secrets/parity-r1/<id:1>");
    assert_eq!(e.response["attributes"]["created"], "<epoch>");
}

#[test]
fn gcp_payloads_and_project_names() {
    let auth = format!("Bearer ya29.{RANDOM}");
    let exchanges = [
        call(
            "secretmanager.googleapis.com",
            "POST",
            "/v1/projects/acme-billing/secrets/parity-r1:addVersion",
            (
                &[("authorization", &auth), ("x-goog-api-key", SESSION)],
                r#"{"payload":{"data":"c3VwZXIgc2VjcmV0IHZhbHVl"}}"#,
            ),
            (
                200,
                &[],
                r#"{"name":"projects/415104041262/secrets/parity-r1/versions/1","state":"ENABLED",
                    "createTime":"2026-01-02T03:04:05.123456Z","secretHidden":"x"}"#,
            ),
        ),
        call(
            "secretmanager.googleapis.com",
            "GET",
            "/v1/projects/acme-billing/secrets/parity-r1/versions/1:access",
            (&[("authorization", &auth)], ""),
            (
                404,
                &[],
                r#"{"error":{"code":404,"status":"NOT_FOUND","message":"acme-billing owns it"}}"#,
            ),
        ),
    ];
    let r = record("gcp", TIME, &exchanges);
    let out = text(&r);
    assert_clean(&out);
    for private in ["acme", "415104041262", "c3VwZXI", "secretHidden"] {
        assert!(!out.contains(private), "{private} in {out}");
    }
    let e = &r.fixture.entries;
    assert_eq!(e[0].op, "projects.secrets.addVersion");
    assert_eq!(e[0].request["projectsId"], "<project:1>");
    assert_eq!(e[0].request["body"]["payload"]["data"], "<secret>");
    assert_eq!(e[0].response["state"], "ENABLED");
    assert_eq!(e[1].op, "projects.secrets.versions.access");
    assert_eq!(e[1].error.as_deref(), Some("NOT_FOUND"));
}

#[test]
fn oci_and_ibm_authored_models() {
    let tenancy = "ocid1.tenancy.oc1..aaaaaaaab4realtenancyocidvaluexyz";
    let oci = [call(
        "notification.us-ashburn-1.oraclecloud.com",
        "POST",
        "/20181201/topics",
        (
            &[(
                "authorization",
                &format!("Signature keyId=\"{tenancy}/u/f\",signature=\"{RANDOM}\""),
            )],
            &format!(r#"{{"name":"parity-r1","compartmentId":"{tenancy}","extra":"{PASSWORD}"}}"#),
        ),
        (
            200,
            &[("opc-request-id", SIGNATURE)],
            r#"{"name":"parity-r1","topicId":"ocid1.onstopic.oc1.iad.aaaaaaaaxyz","lifecycleState":"ACTIVE",
                "apiEndpoint":"https://cell1.notification.us-ashburn-1.oraclecloud.com"}"#,
        ),
    )];
    let r = record("oci", TIME, &oci);
    let out = text(&r);
    assert_clean(&out);
    assert!(!out.contains("aaaaaaaa"), "{out}");
    let e = &r.fixture.entries[0];
    assert_eq!(e.op, "CreateTopic");
    assert_eq!(e.request["body"]["name"], "parity-r1");
    assert_eq!(e.response["lifecycleState"], "ACTIVE");

    let account = "791f5fb10986423e97aa8512f18b7e65";
    let ibm = [call(
        "resource-controller.cloud.ibm.com",
        "POST",
        "/v2/resource_groups",
        (
            &[("authorization", &format!("Bearer {RANDOM}{RANDOM}"))],
            &format!(r#"{{"name":"parity-r1","account_id":"{account}","apikey":"{PASSWORD}"}}"#),
        ),
        (
            201,
            &[],
            &format!(
                r#"{{"id":"0f5e1c8a-2b3d-4e5f-8a9b-0c1d2e3f4a5b","owner":"IBMid-12345678ABCD",
                    "crn":"crn:v1:bluemix:public:resource-controller::a/{account}::resource-group:0f5e1c8a-2b3d-4e5f-8a9b-0c1d2e3f4a5b"}}"#
            ),
        ),
    )];
    let r = record("ibm", TIME, &ibm);
    let out = text(&r);
    assert_clean(&out);
    for private in ["IBMid", "791f5fb1", "0f5e1c8a"] {
        assert!(!out.contains(private), "{private} in {out}");
    }
    assert_eq!(r.fixture.entries[0].op, "create_resource_group");
}

#[test]
fn files_are_private_and_refused_whole() {
    let dir = std::env::temp_dir().join(format!("mcle-parity-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("r.jsonl");
    let good = sqs("CreateQueue", r#"{"QueueName":"q"}"#, 200, "{}");
    let bad = sqs(
        "SendMessage",
        &format!(r#"{{"QueueUrl":"q","MessageBody":"{UNSEEN}"}}"#),
        200,
        "{}",
    );
    let refused = record("aws", TIME, &[good.clone(), bad]);
    assert!(refused.fixture.write(&path, &refused.taint).is_err());
    assert!(!path.exists());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    let r = record("aws", TIME, &[good]);
    r.fixture.write(&path, &r.taint).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let read = mcle_parity::fixture::Fixture::parse(&std::fs::read_to_string(&path).unwrap());
    assert_eq!(read.unwrap().entries.len(), 1);
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn text_before_an_email_address_may_be_anything() {
    let request = r#"{"QueueUrl":"q","MessageBody":"—alice@example.com, é bob@example.com"}"#;
    let r = record("aws", TIME, &[sqs("SendMessage", request, 200, "{}")]);
    assert_eq!(
        r.fixture.entries[0].request["MessageBody"],
        "—<email:1>, é <email:2>"
    );
}

#[test]
fn identifiers_in_echoed_map_keys_are_replaced() {
    let tags = r#""123456789012":"a","alice@example.com":"b","team":"c""#;
    let exchanges = [
        sqs(
            "CreateQueue",
            &format!(r#"{{"QueueName":"q","tags":{{{tags}}}}}"#),
            200,
            "{}",
        ),
        sqs(
            "ListQueueTags",
            r#"{"QueueUrl":"q"}"#,
            200,
            &format!(r#"{{"Tags":{{{tags}}}}}"#),
        ),
    ];
    let r = record("aws", TIME, &exchanges);
    let out = text(&r);
    assert!(
        !out.contains("123456789012") && !out.contains("alice"),
        "{out}"
    );
    assert_eq!(r.fixture.entries[1].response["Tags"]["team"], "c");
}

#[test]
fn cookies_and_calls_that_are_not_kept_still_say_what_is_secret() {
    let request = r#"{"QueueName":"q","tags":{"a":"abc123","b":"bluebird","c":"tulip9","d":"/"}}"#;
    let mut kept = sqs("CreateQueue", request, 200, "{}");
    kept.request
        .headers
        .push(("cookie".into(), "session=abc123".into()));
    let mut challenge = sqs("ListQueues", "{}", 401, "{}");
    challenge.response.headers.extend([
        ("www-authenticate".into(), "Bearer".into()),
        ("set-cookie".into(), "s=bluebird; Path=/".into()),
    ]);
    let mut unreadable = sqs(
        "CreateQueue",
        r#"{"QueueName":"r","tags":{"password":"tulip9"}}"#,
        200,
        "",
    );
    unreadable.response.unreadable = true;
    let r = record("aws", TIME, &[kept, challenge, unreadable]);
    assert_eq!((r.fixture.entries.len(), r.skipped), (1, 1));
    let tags = &r.fixture.entries[0].request["tags"];
    assert_eq!((&tags["a"], &tags["b"], &tags["c"]), {
        let s = &serde_json::Value::from("<secret>");
        (&s.clone(), &s.clone(), &s.clone())
    });
    assert_eq!(tags["d"], "/");
}

#[test]
fn issuer_passwords_are_secret_and_lists_are_compared() {
    let host = "real-vault.vault.azure.net";
    let exchanges = [
        call(
            host,
            "PUT",
            "/certificates/issuers/i?api-version=7.5",
            (
                &[],
                r#"{"provider":"Test","credentials":{"account_id":"a","pwd":"bluebird"}}"#,
            ),
            (200, &[], "{}"),
        ),
        call(
            host,
            "GET",
            "/secrets?api-version=7.5",
            (&[], ""),
            (
                200,
                &[],
                r#"{"value":[{"id":"https://real-vault.vault.azure.net/secrets/s","attributes":{"enabled":true,"exp":1800000000}}]}"#,
            ),
        ),
    ];
    let r = record("azure", TIME, &exchanges);
    let out = text(&r);
    assert!(
        !out.contains("bluebird") && !out.contains("real-vault"),
        "{out}"
    );
    let item = &r.fixture.entries[1].response["value"][0]["attributes"];
    assert_eq!(
        (&item["enabled"], &item["exp"]),
        (&true.into(), &"<epoch>".into())
    );
}

#[test]
fn checksums_of_secrets_are_not_kept() {
    let base = "/v1/projects/p/secrets/s";
    let exchanges = [
        call(
            "secretmanager.googleapis.com",
            "POST",
            &format!("{base}:addVersion"),
            (
                &[],
                r#"{"payload":{"data":"Ymx1ZWJpcmQ=","dataCrc32c":"638834786"}}"#,
            ),
            (200, &[], "{}"),
        ),
        call(
            "secretmanager.googleapis.com",
            "GET",
            &format!("{base}/versions/1:access"),
            (&[], ""),
            (
                200,
                &[],
                r#"{"payload":{"data":"Ymx1ZWJpcmQ=","dataCrc32c":"1638834786"}}"#,
            ),
        ),
    ];
    let r = record("gcp", TIME, &exchanges);
    assert!(!text(&r).contains("638834786"), "{}", text(&r));
    let sent = &r.fixture.entries[0].request["body"]["payload"];
    assert_eq!(sent, &serde_json::json!({"data": "<secret>"}));
}
