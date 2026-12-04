// verifies(L1): ListInstances, LaunchInstance, GetInstance, UpdateInstance, TerminateInstance, InstanceAction, ListVnicAttachments, AttachVnic, GetVnicAttachment, DetachVnic, GetVnic, UpdateVnic, ListPrivateIps, GetPrivateIp, UpdatePrivateIp, ListImages, GetImage, ListBootVolumes, GetBootVolume, UpdateBootVolume, DeleteBootVolume, ListBootVolumeAttachments, GetBootVolumeAttachment, CreateVolume, ListVolumes, GetVolume, UpdateVolume, DeleteVolume, ListVolumeAttachments, AttachVolume, GetVolumeAttachment, DetachVolume, ListVolumeBackupPolicies, GetVolumeBackupPolicy, CreateVolumeBackupPolicyAssignment, GetVolumeBackupPolicyAssetAssignment, GetVolumeBackupPolicyAssignment, DeleteVolumeBackupPolicyAssignment, ListShapes, ListIpv6s
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";
const AD: &str = "Uocm:US-ASHBURN-AD-1";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, &format!("/20160918{path}"), &[], &body)
        .await
}

async fn ok(s: &TestServer, method: &str, path: &str, body: Value) -> Value {
    let r = call(s, method, path, body).await;
    assert_eq!(r.status, 200, "{method} {path}: {:?}", r.json());
    r.json()
}

fn id(v: &Value) -> &str {
    v["id"].as_str().unwrap()
}

#[tokio::test]
async fn instances_volumes_and_attachments() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_core::facade(host, &*a)], vec![a])
    })
    .await;
    let vcn = ok(
        &s,
        "POST",
        "/vcns",
        json!({"compartmentId": T, "cidrBlocks": ["10.0.0.0/16"]}),
    )
    .await;
    let sub = ok(
        &s,
        "POST",
        "/subnets",
        json!({"compartmentId": T, "vcnId": id(&vcn), "cidrBlock": "10.0.1.0/24"}),
    )
    .await;
    let sub2 = ok(
        &s,
        "POST",
        "/subnets",
        json!({"compartmentId": T, "vcnId": id(&vcn), "cidrBlock": "10.0.2.0/24"}),
    )
    .await;

    let images = ok(
        &s,
        "GET",
        &format!(
            "/images?compartmentId={T}&operatingSystem=Oracle%20Linux&operatingSystemVersion=9"
        ),
        Value::Null,
    )
    .await;
    assert_eq!(images.as_array().unwrap().len(), 1);
    let image = id(&images[0]).to_string();
    assert_eq!(
        ok(&s, "GET", &format!("/images/{image}"), Value::Null).await["operatingSystemVersion"],
        "9"
    );
    let shapes = ok(
        &s,
        "GET",
        &format!("/shapes?compartmentId={T}"),
        Value::Null,
    )
    .await;
    assert!(shapes
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["shape"] == "VM.Standard.E4.Flex" && x["isFlexible"] == true));

    let bad = call(&s, "POST", "/instances", json!({"compartmentId": T, "availabilityDomain": AD, "shape": "VM.Nope",
        "createVnicDetails": {"subnetId": id(&sub)}, "sourceDetails": {"sourceType": "image", "imageId": image}})).await;
    assert_eq!(bad.status, 400);
    let vm = ok(
        &s,
        "POST",
        "/instances",
        json!({"compartmentId": T, "availabilityDomain": AD, "shape": "VM.Standard.E4.Flex",
        "displayName": "vm", "shapeConfig": {"ocpus": 2},
        "createVnicDetails": {"subnetId": id(&sub), "assignPublicIp": true},
        "sourceDetails": {"sourceType": "image", "imageId": image}}),
    )
    .await;
    let vm_id = id(&vm).to_string();
    assert_eq!(vm["lifecycleState"], "RUNNING");
    assert_eq!(vm["shapeConfig"]["memoryInGBs"], 32.0);
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/instances?compartmentId={T}"),
            Value::Null
        )
        .await
        .as_array()
        .unwrap()
        .len(),
        1
    );
    assert_eq!(
        ok(
            &s,
            "PUT",
            &format!("/instances/{vm_id}"),
            json!({"displayName": "vm2"})
        )
        .await["displayName"],
        "vm2"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/instances/{vm_id}"), Value::Null).await["displayName"],
        "vm2"
    );
    assert_eq!(
        ok(
            &s,
            "POST",
            &format!("/instances/{vm_id}?action=STOP"),
            Value::Null
        )
        .await["lifecycleState"],
        "STOPPED"
    );
    assert_eq!(
        ok(
            &s,
            "POST",
            &format!("/instances/{vm_id}?action=START"),
            Value::Null
        )
        .await["lifecycleState"],
        "RUNNING"
    );

    let atts = ok(
        &s,
        "GET",
        &format!("/vnicAttachments?compartmentId={T}&instanceId={vm_id}"),
        Value::Null,
    )
    .await;
    assert_eq!(atts.as_array().unwrap().len(), 1);
    let primary_att = id(&atts[0]).to_string();
    let vnic_id = atts[0]["vnicId"].as_str().unwrap().to_string();
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/vnicAttachments/{primary_att}"),
            Value::Null
        )
        .await["lifecycleState"],
        "ATTACHED"
    );
    let vnic = ok(&s, "GET", &format!("/vnics/{vnic_id}"), Value::Null).await;
    assert_eq!(vnic["privateIp"], "10.0.1.2");
    assert_eq!(vnic["isPrimary"], true);
    assert!(vnic["publicIp"].is_string());
    assert_eq!(
        ok(
            &s,
            "PUT",
            &format!("/vnics/{vnic_id}"),
            json!({"skipSourceDestCheck": true})
        )
        .await["skipSourceDestCheck"],
        true
    );
    assert_eq!(
        ok(&s, "GET", &format!("/ipv6?vnicId={vnic_id}"), Value::Null).await,
        json!([])
    );
    let ips = ok(
        &s,
        "GET",
        &format!("/privateIps?vnicId={vnic_id}"),
        Value::Null,
    )
    .await;
    let ip_id = id(&ips[0]).to_string();
    assert_eq!(
        ok(&s, "GET", &format!("/privateIps/{ip_id}"), Value::Null).await["ipAddress"],
        "10.0.1.2"
    );
    assert_eq!(
        ok(
            &s,
            "PUT",
            &format!("/privateIps/{ip_id}"),
            json!({"displayName": "p"})
        )
        .await["displayName"],
        "p"
    );
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("/vnicAttachments/{primary_att}"),
            Value::Null
        )
        .await
        .status,
        400
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/subnets/{}", id(&sub)), Value::Null)
            .await
            .status,
        409
    );

    let second = ok(
        &s,
        "POST",
        "/vnicAttachments",
        json!({"instanceId": vm_id, "nicIndex": 0,
        "createVnicDetails": {"subnetId": id(&sub2), "assignPublicIp": false}}),
    )
    .await;
    let sv = ok(
        &s,
        "GET",
        &format!("/vnics/{}", second["vnicId"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(sv["isPrimary"], false);
    assert_eq!(sv["privateIp"], "10.0.2.2");
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("/vnicAttachments/{}", id(&second)),
            Value::Null
        )
        .await
        .status,
        204
    );

    let boots = ok(
        &s,
        "GET",
        &format!(
            "/bootVolumeAttachments?compartmentId={T}&availabilityDomain={AD}&instanceId={vm_id}"
        ),
        Value::Null,
    )
    .await;
    let boot_att = id(&boots[0]).to_string();
    let boot = boots[0]["bootVolumeId"].as_str().unwrap().to_string();
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/bootVolumeAttachments/{boot_att}"),
            Value::Null
        )
        .await["instanceId"],
        vm_id.as_str()
    );
    assert_eq!(
        ok(&s, "GET", &format!("/bootVolumes/{boot}"), Value::Null).await["sizeInGBs"],
        47
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/bootVolumes?compartmentId={T}&availabilityDomain={AD}"),
            Value::Null
        )
        .await
        .as_array()
        .unwrap()
        .len(),
        1
    );
    assert_eq!(
        ok(
            &s,
            "PUT",
            &format!("/bootVolumes/{boot}"),
            json!({"vpusPerGB": 20})
        )
        .await["vpusPerGB"],
        20
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/bootVolumes/{boot}"), Value::Null)
            .await
            .status,
        409
    );

    let vol = ok(
        &s,
        "POST",
        "/volumes",
        json!({"compartmentId": T, "availabilityDomain": AD}),
    )
    .await;
    let vol_id = id(&vol).to_string();
    assert_eq!(vol["sizeInGBs"], 50);
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/volumes?compartmentId={T}"),
            Value::Null
        )
        .await
        .as_array()
        .unwrap()
        .len(),
        1
    );
    assert_eq!(
        ok(
            &s,
            "PUT",
            &format!("/volumes/{vol_id}"),
            json!({"sizeInGBs": 100})
        )
        .await["sizeInGBs"],
        100
    );
    assert_eq!(
        ok(&s, "GET", &format!("/volumes/{vol_id}"), Value::Null).await["sizeInGBs"],
        100
    );

    let policies = ok(&s, "GET", "/volumeBackupPolicies", Value::Null).await;
    let gold = id(&policies[0]).to_string();
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/volumeBackupPolicies/{gold}"),
            Value::Null
        )
        .await["displayName"],
        "gold"
    );
    let pa = ok(
        &s,
        "POST",
        "/volumeBackupPolicyAssignments",
        json!({"assetId": vol_id, "policyId": gold}),
    )
    .await;
    assert_eq!(
        call(
            &s,
            "POST",
            "/volumeBackupPolicyAssignments",
            json!({"assetId": vol_id, "policyId": gold})
        )
        .await
        .status,
        409
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/volumeBackupPolicyAssignments?assetId={vol_id}"),
            Value::Null
        )
        .await
        .as_array()
        .unwrap()
        .len(),
        1
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/volumeBackupPolicyAssignments/{}", id(&pa)),
            Value::Null
        )
        .await["policyId"],
        gold.as_str()
    );
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("/volumeBackupPolicyAssignments/{}", id(&pa)),
            Value::Null
        )
        .await
        .status,
        204
    );

    let va = ok(
        &s,
        "POST",
        "/volumeAttachments",
        json!({"type": "iscsi", "instanceId": vm_id, "volumeId": vol_id}),
    )
    .await;
    assert_eq!(va["attachmentType"], "iscsi");
    assert_eq!(va["port"], 3260);
    assert_eq!(
        call(
            &s,
            "POST",
            "/volumeAttachments",
            json!({"type": "paravirtualized", "instanceId": vm_id, "volumeId": vol_id})
        )
        .await
        .status,
        409
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/volumeAttachments/{}", id(&va)),
            Value::Null
        )
        .await["lifecycleState"],
        "ATTACHED"
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/volumeAttachments?compartmentId={T}&instanceId={vm_id}"),
            Value::Null
        )
        .await
        .as_array()
        .unwrap()
        .len(),
        1
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/volumes/{vol_id}"), Value::Null)
            .await
            .status,
        409
    );
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("/volumeAttachments/{}", id(&va)),
            Value::Null
        )
        .await
        .status,
        204
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/volumes/{vol_id}"), Value::Null)
            .await
            .status,
        204
    );

    assert_eq!(
        call(&s, "DELETE", &format!("/instances/{vm_id}"), Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        call(&s, "GET", &format!("/vnics/{vnic_id}"), Value::Null)
            .await
            .status,
        404
    );
    assert_eq!(
        call(&s, "GET", &format!("/bootVolumes/{boot}"), Value::Null)
            .await
            .status,
        404
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/subnets/{}", id(&sub)), Value::Null)
            .await
            .status,
        204
    );
}
