# verifies(L2): azure/sql: LongTermRetentionPolicies_Get, LongTermRetentionPolicies_CreateOrUpdate, LongTermRetentionPolicies_ListByDatabase
# verifies(L2): azure/sql: BackupShortTermRetentionPolicies_Get, BackupShortTermRetentionPolicies_CreateOrUpdate, BackupShortTermRetentionPolicies_Update, BackupShortTermRetentionPolicies_ListByDatabase
# verifies(L2): azure/sql: GeoBackupPolicies_Get, GeoBackupPolicies_CreateOrUpdate, GeoBackupPolicies_List
# verifies(L2): azure/sql: DatabaseSecurityAlertPolicies_Get, DatabaseSecurityAlertPolicies_CreateOrUpdate, DatabaseSecurityAlertPolicies_ListByDatabase
# verifies(L2): azure/sql: TransparentDataEncryptions_Get, TransparentDataEncryptions_CreateOrUpdate, TransparentDataEncryptions_ListByDatabase, Databases_Pause, Databases_Resume
"""A SQL database's policies through the SQL SDK: defaults, limits, the database they belong to
and what they change on it."""
import datetime
import uuid

import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.mgmt.resource.resources import ResourceManagementClient
from azure.mgmt.sql import SqlManagementClient

from azure_iam import Enforced, holder, https  # noqa: F401
from test_azure_arm_resources import SUB, _Bearer, _UnusedCredential


def server(mcle, sku="S0"):
    def make(cls):
        return cls(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())

    run = uuid.uuid4().hex[:8]
    group, name = f"rg-pol-{run}", f"srv-{run}"
    make(ResourceManagementClient).resource_groups.create_or_update(group, {"location": "eastus"})
    client = make(SqlManagementClient)
    client.servers.begin_create_or_update(group, name, {"location": "eastus", "properties": {
        "administratorLogin": "boss", "administratorLoginPassword": "Passw0rd!x"}}).result()
    client.databases.begin_create_or_update(group, name, "app", {"location": "eastus", "sku": {"name": sku}}).result()
    return client, (group, name, "app")


def props(**values):
    return {"properties": values}


def refused(call, code="InvalidParameterValue"):
    with pytest.raises(HttpResponseError) as e:
        call()
    assert e.value.error.code == code, e.value.error


def write(operations, *args):
    """Releases differ in whether a policy write is a long-running operation."""
    if hasattr(operations, "begin_create_or_update"):
        return operations.begin_create_or_update(*args).result()
    return operations.create_or_update(*args)


def encryption(tde, db, value=None):
    """The 2014 API, which older releases call, names the state `status`."""
    policy = tde.get(*db, "current")
    name = "state" if hasattr(policy, "state") else "status"
    if value:
        write(tde, *db, "current", props(**{name: value}))
        policy = tde.get(*db, "current")
    return getattr(policy, name)


def listed(operations, db):
    call = getattr(operations, "list_by_database", None) or operations.list
    return [p.name for p in call(*db)]


def test_retention(mcle):
    client, db = server(mcle)
    short, long = client.backup_short_term_retention_policies, client.long_term_retention_policies
    made = client.databases.get(*db)
    assert short.get(*db, "default").retention_days == 7
    assert made.earliest_restore_date == made.creation_date

    kept = write(short, *db, "default", props(retentionDays=14))
    assert kept.retention_days == 14 and kept.diff_backup_interval_in_hours == 12
    assert short.begin_update(*db, "default", props(diffBackupIntervalInHours=24)).result().retention_days == 14
    assert listed(short, db) == ["default"]
    for bad in (props(retentionDays=36), props(retentionDays=0), props(retentionDays=7, diffBackupIntervalInHours=6)):
        refused(lambda: write(short, *db, "default", bad))
    assert short.get(*db, "default").retention_days == 14
    since = client.databases.get(*db).earliest_restore_date
    assert since >= made.creation_date and datetime.datetime.now(datetime.timezone.utc) - since \
        < datetime.timedelta(days=15)

    assert long.get(*db, "default").weekly_retention == "PT0S"
    weekly = write(long, *db, "default", props(weeklyRetention="P4W"))
    assert weekly.weekly_retention == "P4W" and weekly.monthly_retention == "PT0S"
    yearly = write(long, *db, "default", props(yearlyRetention="P5Y", weekOfYear=20))
    assert yearly.week_of_year == 20 and yearly.weekly_retention == "PT0S"
    assert listed(long, db) == ["default"]
    for bad in (props(weeklyRetention="4 weeks"), props(yearlyRetention="P11Y", weekOfYear=1),
                props(yearlyRetention="P1Y"), props(yearlyRetention="P1Y", weekOfYear=60)):
        refused(lambda: write(long, *db, "default", bad))
    refused(lambda: write(short, *db, "other", props(retentionDays=7)))

    basic, little = server(mcle, "Basic")
    refused(lambda: write(basic.backup_short_term_retention_policies, *little, "default", props(retentionDays=8)))


def test_security_encryption_and_geo_backup(mcle):
    client, db = server(mcle)
    alerts, tde, geo = (client.database_security_alert_policies, client.transparent_data_encryptions,
                        client.geo_backup_policies)
    assert alerts.get(*db, "Default").state == "Disabled"
    on = alerts.create_or_update(*db, "Default", props(state="Enabled", disabledAlerts=["Sql_Injection"]))
    assert on.state == "Enabled" and on.disabled_alerts == ["Sql_Injection"] and on.retention_days == 0
    assert listed(alerts, db) == ["Default"]
    refused(lambda: alerts.create_or_update(*db, "Default", props(state="On")))
    refused(lambda: alerts.create_or_update(*db, "Default", props(state="Enabled", disabledAlerts=["Spam"])))

    assert encryption(tde, db) == "Enabled"
    assert encryption(tde, db, "Disabled") == "Disabled"
    if hasattr(tde, "list_by_database"):
        assert [p.state for p in tde.list_by_database(*db)] == ["Disabled"]
    refused(lambda: encryption(tde, db, "Off"))

    assert geo.get(*db, "Default").state == "Enabled"
    assert geo.create_or_update(*db, "Default", props(state="Disabled")).state == "Disabled"
    assert listed(geo, db) == ["Default"]
    refused(lambda: geo.create_or_update(*db, "Default", props(state="Sometimes")))

    # A policy lives and dies with its database.
    nowhere = (db[0], db[1], "nope")
    refused(lambda: alerts.create_or_update(*nowhere, "Default", props(state="Enabled")), "ParentResourceNotFound")
    client.databases.begin_delete(*db).result()
    with pytest.raises(ResourceNotFoundError):
        tde.get(*db, "current")


def test_pause_and_resume(mcle):
    client, db = server(mcle, "DW100c")
    client.databases.begin_pause(*db).result()
    assert client.databases.get(*db).status == "Paused"
    client.databases.begin_resume(*db).result()
    assert client.databases.get(*db).status == "Online"
    other, plain = server(mcle)
    refused(lambda: other.databases.begin_pause(*plain).result(), "UnsupportedDatabaseOperation")


def test_access(https, monkeypatch):
    admin = holder(https, monkeypatch, "Contributor", SqlManagementClient)
    reader = holder(https, monkeypatch, "Reader", SqlManagementClient)
    name = f"srv-{uuid.uuid4().hex[:8]}"
    db = ("scoped", name, "app")
    with Enforced(https[0]):
        admin.servers.begin_create_or_update("scoped", name, {"location": "eastus"}).result()
        admin.databases.begin_create_or_update(*db, {"location": "eastus"}).result()
        write(admin.backup_short_term_retention_policies, *db, "default", props(retentionDays=10))
        assert reader.backup_short_term_retention_policies.get(*db, "default").retention_days == 10
        assert encryption(reader.transparent_data_encryptions, db) == "Enabled"
        for call in [lambda: write(reader.backup_short_term_retention_policies, *db, "default",
                                   props(retentionDays=9)),
                     lambda: reader.database_security_alert_policies.create_or_update(
                         *db, "Default", props(state="Enabled")),
                     lambda: write(reader.long_term_retention_policies, *db, "default", props()),
                     lambda: reader.databases.begin_pause(*db).result()]:
            refused(call, "AuthorizationFailed")
        admin.servers.begin_delete("scoped", name).result()
