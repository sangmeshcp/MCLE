# verifies(L2): ibm/vpc: create_share, list_shares, get_share, update_share, delete_share
# verifies(L2): ibm/vpc: create_share_mount_target, list_share_mount_targets, get_share_mount_target, update_share_mount_target, delete_share_mount_target
# verifies(L2): ibm/vpc: create_share_snapshot, list_share_snapshots, get_share_snapshot, update_share_snapshot, delete_share_snapshot
"""VPC file shares with the IBM VPC SDK."""
import pytest

from test_ibm_users_roles import status, world  # noqa: F401  (fixture)
from test_ibm_vpc_appliances import ZONE, network, vpc_client

SHARE = {"name": "files", "profile": {"name": "dp2"}, "size": 100, "zone": ZONE}


def test_share_lifecycle(world):  # noqa: F811
    v = vpc_client(world, world.admin)
    vpc, _ = network(v, "shares")

    share = v.create_share({**SHARE, "mount_targets": [{"name": "first", "vpc": {"id": vpc["id"]}}]}).get_result()
    sid = share["id"]
    assert (share["size"], share["iops"], share["lifecycle_state"]) == (100, 100, "stable")
    assert [t["name"] for t in share["mount_targets"]] == ["first"]
    assert [s["id"] for s in v.list_shares(name="files").get_result()["shares"]] == [sid]

    assert v.update_share(sid, {"size": 200, "name": "renamed"}).get_result()["size"] == 200
    assert v.get_share(sid).get_result()["name"] == "renamed"
    assert status(lambda: v.update_share(sid, {"size": 50})) == 400
    assert status(lambda: v.create_share({**SHARE, "name": "bad", "profile": {"name": "tier-3iops"}})) == 400
    assert status(lambda: v.create_share({**SHARE, "name": "bad", "encryption_key": {"crn": "x"}})) == 400

    second = v.create_share_mount_target(sid, {"name": "second", "vpc": {"id": vpc["id"]}}).get_result()
    assert v.get_share_mount_target(sid, second["id"]).get_result()["vpc"]["id"] == vpc["id"]
    assert v.update_share_mount_target(sid, second["id"], {"name": "other"}).get_result()["name"] == "other"
    targets = v.list_share_mount_targets(sid).get_result()["mount_targets"]
    assert sorted(t["name"] for t in targets) == ["first", "other"]

    snap = v.create_share_snapshot(sid, name="monday").get_result()
    assert (snap["minimum_size"], snap["status"]) == (200, "available")
    assert v.get_share_snapshot(sid, snap["id"]).get_result()["name"] == "monday"
    assert v.update_share_snapshot(sid, snap["id"], {"name": "tuesday"}).get_result()["name"] == "tuesday"
    assert len(v.list_share_snapshots(sid).get_result()["snapshots"]) == 1
    assert v.get_share(sid).get_result()["snapshot_count"] == 1
    v.delete_share_snapshot(sid, snap["id"])
    assert v.list_share_snapshots(sid).get_result()["snapshots"] == []

    assert status(lambda: v.delete_share(sid)) == 409
    assert status(lambda: v.delete_vpc(vpc["id"])) == 409
    for t in targets:
        assert v.delete_share_mount_target(sid, t["id"]).get_status_code() == 202
    assert v.delete_share(sid).get_status_code() == 202
    with pytest.raises(Exception):
        v.get_share(sid)
