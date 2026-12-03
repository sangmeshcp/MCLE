#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/compute: VirtualMachines_CreateOrUpdate, VirtualMachines_Get, VirtualMachines_Update, VirtualMachines_List, VirtualMachines_ListAll, VirtualMachines_Delete, VirtualMachines_InstanceView, VirtualMachines_Start, VirtualMachines_PowerOff, VirtualMachines_Deallocate, VirtualMachines_Restart, VirtualMachineExtensions_CreateOrUpdate, VirtualMachineExtensions_Get, VirtualMachineExtensions_Update, VirtualMachineExtensions_List, VirtualMachineExtensions_Delete, Disks_CreateOrUpdate, Disks_Get, Disks_Update, Disks_List, Disks_ListByResourceGroup, Disks_Delete

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";
const RG: &str = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg";

async fn call(s: &TestServer, method: &str, path: &str, v: &str, body: Value) -> TestResponse {
    s.json(method, &format!("{path}?api-version={v}"), &[], &body)
        .await
}

fn power(r: &TestResponse) -> String {
    r.json()["statuses"][1]["code"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn virtual_machines_extensions_and_disks() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_compute::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let v = "2024-03-01";
    let dv = "2023-04-02";
    let vm = format!("{RG}/providers/Microsoft.Compute/virtualMachines/vm1");
    let body = json!({"location": "eastus", "properties": {
        "hardwareProfile": {"vmSize": "Standard_B1s"},
        "additionalCapabilities": {},
        "osProfile": {"computerName": "vm1", "adminUsername": "u", "adminPassword": "secret",
            "linuxConfiguration": {"disablePasswordAuthentication": false}},
        "storageProfile": {"osDisk": {"createOption": "FromImage", "caching": "ReadWrite",
            "managedDisk": {"storageAccountType": "Standard_LRS"}}}}});
    let r = call(&s, "PUT", &vm, v, body.clone()).await;
    assert_eq!(r.status, 201);
    let p = &r.json()["properties"];
    assert!(p.get("additionalCapabilities").is_none());
    assert!(p["osProfile"].get("adminPassword").is_none());
    let vm_id = p["vmId"].as_str().unwrap().to_string();
    let disk = p["storageProfile"]["osDisk"]["managedDisk"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(disk.starts_with(&format!(
        "{RG}/providers/Microsoft.Compute/disks/vm1_OsDisk_1_"
    )));
    let d = call(&s, "GET", &disk, dv, Value::Null).await;
    assert_eq!(d.json()["properties"]["diskState"], "Attached");
    assert_eq!(d.json()["managedBy"], vm.as_str());

    let r = call(&s, "PUT", &vm, v, body).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["properties"]["vmId"], vm_id.as_str());
    let r = call(&s, "PATCH", &vm, v, json!({"tags": {"env": "dev"}})).await;
    assert_eq!(r.json()["tags"]["env"], "dev");
    assert_eq!(
        call(&s, "GET", &vm, v, Value::Null).await.json()["properties"]["storageProfile"]["osDisk"]
            ["managedDisk"]["id"],
        disk.as_str()
    );
    for list in [
        format!("{SUB}/providers/Microsoft.Compute/virtualMachines"),
        format!("{RG}/providers/Microsoft.Compute/virtualMachines"),
    ] {
        assert_eq!(
            call(&s, "GET", &list, v, Value::Null).await.json()["value"][0]["name"],
            "vm1"
        );
    }

    let iv = format!("{vm}/instanceView");
    assert_eq!(
        power(&call(&s, "GET", &iv, v, Value::Null).await),
        "PowerState/running"
    );
    for (action, state) in [
        ("powerOff", "stopped"),
        ("start", "running"),
        ("deallocate", "deallocated"),
        ("restart", "running"),
    ] {
        let r = call(&s, "POST", &format!("{vm}/{action}"), v, Value::Null).await;
        assert_eq!(r.status, 200);
        assert_eq!(
            power(&call(&s, "GET", &iv, v, Value::Null).await),
            format!("PowerState/{state}")
        );
    }

    let ext = format!("{vm}/extensions/script");
    let r = call(&s, "PUT", &ext, v, json!({"location": "eastus", "properties": {"publisher": "Microsoft.Azure.Extensions", "type": "CustomScript", "typeHandlerVersion": "2.1"}})).await;
    assert_eq!(r.status, 201);
    let r = call(
        &s,
        "PATCH",
        &ext,
        v,
        json!({"properties": {"autoUpgradeMinorVersion": true}}),
    )
    .await;
    assert_eq!(r.json()["properties"]["autoUpgradeMinorVersion"], true);
    assert_eq!(
        call(&s, "GET", &ext, v, Value::Null).await.json()["properties"]["type"],
        "CustomScript"
    );
    assert_eq!(
        call(&s, "GET", &format!("{vm}/extensions"), v, Value::Null)
            .await
            .json()["value"][0]["name"],
        "script"
    );
    assert_eq!(call(&s, "DELETE", &ext, v, Value::Null).await.status, 200);

    assert_eq!(call(&s, "DELETE", &vm, v, Value::Null).await.status, 200);
    assert_eq!(call(&s, "GET", &vm, v, Value::Null).await.status, 404);
    let d = call(&s, "GET", &disk, dv, Value::Null).await;
    assert_eq!(d.json()["properties"]["diskState"], "Unattached");
    assert!(d.json().get("managedBy").is_none());

    let data = format!("{RG}/providers/Microsoft.Compute/disks/data1");
    let r = call(&s, "PUT", &data, dv, json!({"location": "eastus", "properties": {"creationData": {"createOption": "Empty"}, "diskSizeGB": 8}})).await;
    assert_eq!(r.status, 200);
    let r = call(
        &s,
        "PATCH",
        &data,
        dv,
        json!({"properties": {"diskSizeGB": 16}}),
    )
    .await;
    assert_eq!(r.json()["properties"]["diskSizeGB"], 16);
    for list in [
        format!("{SUB}/providers/Microsoft.Compute/disks"),
        format!("{RG}/providers/Microsoft.Compute/disks"),
    ] {
        assert_eq!(
            call(&s, "GET", &list, dv, Value::Null).await.json()["value"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
    for d in [&data, &disk] {
        assert_eq!(call(&s, "DELETE", d, dv, Value::Null).await.status, 200);
    }
}
