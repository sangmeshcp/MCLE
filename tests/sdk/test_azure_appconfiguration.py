# verifies(L2): azure/appconfigdata: GetKeyValue, CheckKeyValue, PutKeyValue, DeleteKeyValue, GetKeyValues, CheckKeyValues, GetKeys, CheckKeys
# verifies(L2): azure/appconfigdata: GetLabels, CheckLabels, PutLock, DeleteLock, GetRevisions, CheckRevisions
# verifies(L2): azure/appconfigdata: GetSnapshots, CheckSnapshots, GetSnapshot, CheckSnapshot, CreateSnapshot, UpdateSnapshot, GetOperationDetails
# verifies(L2): azure/appconfiguration: ConfigurationStores_Create, ConfigurationStores_Get, ConfigurationStores_Update, ConfigurationStores_Delete
# verifies(L2): azure/appconfiguration: ConfigurationStores_List, ConfigurationStores_ListByResourceGroup, ConfigurationStores_ListKeys, ConfigurationStores_RegenerateKey
# verifies(L1): azure/appconfiguration: Replicas_Create, Replicas_Get, Replicas_ListByConfigurationStore, Replicas_Delete
# verifies(L2): azure/appconfiguration: Operations_CheckNameAvailability, Operations_RegionalCheckNameAvailability, KeyValues_Get, KeyValues_CreateOrUpdate, KeyValues_Delete
import time
import uuid
from datetime import datetime, timezone

import pytest
from azure.appconfiguration import (
    AzureAppConfigurationClient,
    ConfigurationSetting,
    ConfigurationSettingsFilter,
    FeatureFlagConfigurationSetting,
    SnapshotStatus,
)
from azure.core import MatchConditions
from azure.core.exceptions import (
    HttpResponseError,
    ResourceExistsError,
    ResourceModifiedError,
    ResourceNotFoundError,
)
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.appconfiguration import AppConfigurationManagementClient

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _Host(SansIOHTTPPolicy):
    """Addresses a named store while connecting to the emulator."""

    def __init__(self, url, store):
        self.url, self.store = url, store

    def on_request(self, request):
        r = request.http_request
        r.url = r.url.replace(f"https://{self.store}.azconfig.io", self.url)
        r.headers["Host"] = f"{self.store}.azconfig.io"


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def data_client(https, store):
    # Older SDKs assume an https endpoint.
    url, bundle = https
    conn = f"Endpoint={url};Id=id-1;Secret=c2VjcmV0"
    return AzureAppConfigurationClient.from_connection_string(
        conn, per_retry_policies=[_Host(url, store)], connection_verify=bundle)


@pytest.fixture
def cfg(mcle_https):
    return data_client(mcle_https, f"s{uuid.uuid4().hex[:8]}")


@pytest.fixture
def mgmt(mcle):
    return AppConfigurationManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())


def test_settings_etags_and_locks(cfg):
    s = cfg.add_configuration_setting(ConfigurationSetting(key="app:url", label="prod", value="a",
                                                           content_type="text/plain", tags={"t": "1"}))
    assert (s.key, s.label, s.value, s.tags, s.read_only) == ("app:url", "prod", "a", {"t": "1"}, False)
    with pytest.raises(ResourceExistsError):
        cfg.add_configuration_setting(ConfigurationSetting(key="app:url", label="prod", value="b"))
    got = cfg.get_configuration_setting("app:url", label="prod")
    assert got.etag == s.etag and got.content_type == "text/plain"
    assert cfg.get_configuration_setting("app:url", label="prod", etag=s.etag,
                                         match_condition=MatchConditions.IfModified) is None

    s2 = cfg.set_configuration_setting(ConfigurationSetting(key="app:url", label="prod", value="b"))
    assert s2.etag != s.etag
    stale = ConfigurationSetting(key="app:url", label="prod", value="c", etag=s.etag)
    with pytest.raises(ResourceModifiedError):
        cfg.set_configuration_setting(stale, match_condition=MatchConditions.IfNotModified)

    cfg.set_configuration_setting(ConfigurationSetting(key="app/path", value="nolabel"))
    assert cfg.get_configuration_setting("app/path").value == "nolabel"
    with pytest.raises(ResourceNotFoundError):
        cfg.get_configuration_setting("app/path", label="prod")

    locked = cfg.set_read_only(s2)
    assert locked.read_only is True
    with pytest.raises(HttpResponseError) as e:
        cfg.set_configuration_setting(ConfigurationSetting(key="app:url", label="prod", value="x"))
    assert e.value.status_code == 409
    cfg.set_read_only(locked, False)

    assert cfg.delete_configuration_setting("app:url", label="prod").value == "b"
    with pytest.raises(ResourceNotFoundError):
        cfg.get_configuration_setting("app:url", label="prod")
    assert cfg.delete_configuration_setting("app:url", label="prod") is None


def test_filters_revisions_and_time_travel(cfg):
    for key, label in [("a:1", None), ("a:2", "dev"), ("a:2", "prod"), ("b:1", "dev")]:
        cfg.set_configuration_setting(ConfigurationSetting(key=key, label=label, value=f"{key}-{label}",
                                                           tags={"team": key[0]}))
    keys = lambda it: sorted((s.key, s.label) for s in it)
    assert keys(cfg.list_configuration_settings(key_filter="a:*")) == [("a:1", None), ("a:2", "dev"), ("a:2", "prod")]
    assert keys(cfg.list_configuration_settings(label_filter="dev")) == [("a:2", "dev"), ("b:1", "dev")]
    assert keys(cfg.list_configuration_settings(label_filter="\0")) == [("a:1", None)]
    assert keys(cfg.list_configuration_settings(key_filter="a:1,b:1")) == [("a:1", None), ("b:1", "dev")]
    assert keys(cfg.list_configuration_settings(tags_filter=["team=b"])) == [("b:1", "dev")]
    selected = list(cfg.list_configuration_settings(key_filter="b:1", fields=["key", "value"]))
    assert selected[0].value == "b:1-dev" and selected[0].label is None

    assert sorted(l.name or "" for l in cfg.list_labels()) == ["", "dev", "prod"]
    assert keys(cfg.list_configuration_settings(key_filter="*", label_filter="d*")) == [("a:2", "dev"), ("b:1", "dev")]

    before = datetime.now(timezone.utc)
    time.sleep(1.1)
    cfg.set_configuration_setting(ConfigurationSetting(key="a:1", value="new"))
    revs = list(cfg.list_revisions(key_filter="a:1"))
    assert [r.value for r in revs] == ["new", "a:1-None"]
    old = list(cfg.list_configuration_settings(key_filter="a:1", accept_datetime=before.isoformat()))
    assert [s.value for s in old] == ["a:1-None"]

    for i in range(105):
        cfg.set_configuration_setting(ConfigurationSetting(key=f"many:{i:03}", value=str(i)))
    pages = list(cfg.list_configuration_settings(key_filter="many:*").by_page())
    assert [len(list(p)) for p in pages] == [100, 5]


def test_feature_flags_and_snapshots(cfg):
    flag = cfg.set_configuration_setting(FeatureFlagConfigurationSetting("beta", enabled=True))
    assert flag.key == ".appconfig.featureflag/beta"
    back = cfg.get_configuration_setting(".appconfig.featureflag/beta")
    assert isinstance(back, FeatureFlagConfigurationSetting) and back.enabled is True

    cfg.set_configuration_setting(ConfigurationSetting(key="snap:a", value="1"))
    cfg.set_configuration_setting(ConfigurationSetting(key="snap:a", label="x", value="2"))
    name = f"snap{uuid.uuid4().hex[:6]}"
    snap = cfg.begin_create_snapshot(name, [ConfigurationSettingsFilter(key="snap:*", label="*")],
                                     composition_type="key_label", retention_period=3600, tags={"k": "v"}).result()
    assert (snap.name, snap.status, snap.items_count, snap.tags) == (name, SnapshotStatus.READY, 2, {"k": "v"})
    cfg.set_configuration_setting(ConfigurationSetting(key="snap:a", value="changed"))
    frozen = sorted(s.value for s in cfg.list_configuration_settings(snapshot_name=name))
    assert frozen == ["1", "2"]
    assert name in [s.name for s in cfg.list_snapshots()]

    archived = cfg.archive_snapshot(name)
    assert archived.status == SnapshotStatus.ARCHIVED and archived.expires is not None
    assert [s.name for s in cfg.list_snapshots(status=["archived"]) if s.name == name] == [name]
    assert cfg.recover_snapshot(name).status == SnapshotStatus.READY
    with pytest.raises(ResourceExistsError):
        cfg.begin_create_snapshot(name, [ConfigurationSettingsFilter(key="*")]).result()
    with pytest.raises(ResourceNotFoundError):
        cfg.get_snapshot("missing")


def test_stores_and_shared_key_values(mgmt, mcle_https):
    rg, store = "rg-appconfig", f"cfg{uuid.uuid4().hex[:6]}"
    assert mgmt.operations.check_name_availability({"name": store, "type": "Microsoft.AppConfiguration/configurationStores"}).name_available
    s = mgmt.configuration_stores.begin_create(rg, store, {"location": "eastus", "sku": {"name": "standard"}}).result()
    assert s.endpoint == f"https://{store}.azconfig.io" and s.provisioning_state == "Succeeded"
    assert not mgmt.operations.regional_check_name_availability(
        "eastus", {"name": store, "type": "Microsoft.AppConfiguration/configurationStores"}).name_available
    mgmt.configuration_stores.begin_update(rg, store, {"tags": {"env": "dev"}}).result()
    assert mgmt.configuration_stores.get(rg, store).tags == {"env": "dev"}
    assert store in [x.name for x in mgmt.configuration_stores.list()]
    assert store in [x.name for x in mgmt.configuration_stores.list_by_resource_group(rg)]

    keys = list(mgmt.configuration_stores.list_keys(rg, store))
    assert {k.name for k in keys} == {"Primary", "Secondary", "Primary Read Only", "Secondary Read Only"}
    primary = keys[0]
    assert primary.connection_string.startswith(f"Endpoint=https://{store}.azconfig.io;Id=")
    assert mgmt.configuration_stores.regenerate_key(rg, store, {"id": primary.id}).value == primary.value

    kv = mgmt.key_values.create_or_update(rg, store, "app:color$blue", {"value": "#00f", "tags": {"a": "b"}})
    assert (kv.key, kv.label, kv.value) == ("app:color", "blue", "#00f")
    data = data_client(mcle_https, store)
    assert data.get_configuration_setting("app:color", label="blue").value == "#00f"
    data.set_configuration_setting(ConfigurationSetting(key="app:color", label="blue", value="#0ff"))
    assert mgmt.key_values.get(rg, store, "app:color$blue").value == "#0ff"
    mgmt.key_values.begin_delete(rg, store, "app:color$blue").result()
    with pytest.raises(ResourceNotFoundError):
        data.get_configuration_setting("app:color", label="blue")

    rep = mgmt.replicas.begin_create(rg, store, "west", {"location": "westus"}).result()
    assert rep.provisioning_state == "Succeeded"
    assert mgmt.replicas.get(rg, store, "west").location == "westus"
    assert [r.name for r in mgmt.replicas.list_by_configuration_store(rg, store)] == ["west"]
    mgmt.replicas.begin_delete(rg, store, "west").result()

    mgmt.configuration_stores.begin_delete(rg, store).result()
    with pytest.raises(ResourceNotFoundError):
        mgmt.configuration_stores.get(rg, store)
