"""IBM operations whose official client has no usable Python release, driven by IBM's Go SDKs.

Each test starts an emulator and runs one test function of tests/sdk/go against it. A missing Go
toolchain fails the test: these are the only proof of the levels claimed below."""
# The client of each service: IBM/cloud-databases-go-sdk, IBM/appconfiguration-go-admin-sdk and
# IBM/ibm-cos-sdk-go-config, IBM-Cloud/container-services-go-sdk, IBM/logs-go-sdk and
# IBM/platform-services-go-sdk (Activity Tracker and Logs Routing) and IBM/eventstreams-go-sdk, at the versions pinned in go/go.mod.
#
# verifies(L2): ibm/clouddatabases: list_deployables, list_regions, get_deployment_info, create_database_user, update_user
# verifies(L2): ibm/clouddatabases: get_connection, complete_connection, list_remotes, list_deployment_tasks, get_task
# verifies(L2): ibm/clouddatabases: list_deployment_backups, start_ondemand_backup, get_backup_info, get_pitr_data
# verifies(L2): ibm/clouddatabases: list_deployment_scaling_groups, get_default_scaling_groups, set_deployment_scaling_group
# verifies(L2): ibm/clouddatabases: get_autoscaling_conditions, set_autoscaling_conditions, get_allowlist, set_allowlist
# verifies(L2): ibm/clouddatabases: add_allowlist_entry, delete_allowlist_entry
# verifies(L2): ibm/appconfiguration: list_environments, create_environment, get_environment, update_environment, delete_environment
# verifies(L2): ibm/appconfiguration: list_collections, create_collection, get_collection, update_collection, delete_collection
# verifies(L2): ibm/appconfiguration: list_segments, create_segment, get_segment, update_segment, delete_segment
# verifies(L2): ibm/appconfiguration: list_features, create_feature, get_feature, update_feature, update_feature_values
# verifies(L2): ibm/appconfiguration: delete_feature, toggle_feature, list_properties, create_property, get_property
# verifies(L2): ibm/appconfiguration: update_property, update_property_values, delete_property
# verifies(L2): ibm/cosconfig: get_bucket_config, update_bucket_config
# verifies(L2): ibm/containers: create_cluster, get_cluster, get_vpc_cluster, list_clusters, remove_cluster
# verifies(L2): ibm/containers: get_kubeconfig, list_cluster_albs, create_worker_pool, get_worker_pool, list_workers
# verifies(L2): ibm/containers: get_worker, add_worker_pool_zone, remove_worker_pool_zone, resize_worker_pool
# verifies(L2): ibm/containers: patch_worker_pool, set_worker_pool_labels, set_worker_pool_taints, delete_worker_pool
# verifies(L2): ibm/containers: list_clusters_v1
# verifies(L2): ibm/clouddatabases: delete_database_user, update_database_configuration
# verifies(L2): ibm/logs: Query
# verifies(L2): ibm/atracker: create_target, list_targets, get_target, replace_target, delete_target
# verifies(L2): ibm/atracker: create_route, list_routes, get_route, replace_route, delete_route, get_settings, put_settings
# verifies(L2): ibm/logs-router: create_target, list_targets, get_target, update_target, delete_target
# verifies(L2): ibm/eventstreams: create_topic, list_topics, get_topic, update_topic, delete_topic, delete_topic_records
import os
import shutil
import subprocess
from pathlib import Path

import pytest

from compute_fake import emulator, linux
from conftest import start

GO_DIR = Path(__file__).parent / "go"


def run_go(name, url=None):
    go = shutil.which("go")
    assert go, "Go is required to run IBM's Go SDK tests (see tests/sdk/go/go.mod)"
    for url in [url] if url else start():
        r = subprocess.run(
            [go, "test", "-mod=readonly", "-count=1", "-v", "-run", f"^{name}$", "."],
            cwd=GO_DIR, env={**os.environ, "MCLE_URL": url, "NO_PROXY": "localhost,127.0.0.1"},
            capture_output=True, text=True, timeout=600)
        assert r.returncode == 0, r.stdout + r.stderr
        # A name that matches nothing also exits 0.
        assert f"--- PASS: {name} " in r.stdout, r.stdout + r.stderr


@pytest.mark.parametrize("name", [
    "TestDatabasesDeploymentAndUsers",
    "TestDatabasesConnectionKinds",
    "TestDatabasesScalingAndNetwork",
    "TestDatabasesBackupsAndTasks",
    "TestDatabasesAccess",
    "TestConfigurationGroups",
    "TestConfigurationFeaturesAndProperties",
    "TestConfigurationAccess",
    "TestBucketConfig",
    "TestBucketConfigAccess",
    "TestContainersClusters",
    "TestContainersAccess",
    "TestContainersWorkerPools",
    "TestContainersWorkerPoolAccess",
    "TestCloudLogsQuery",
    "TestEventRouting",
    "TestLogsRouting",
    "TestEventStreamsTopics",
    "TestEventStreamsRecords",
    "TestEventStreamsAccess",
])
def test_ibm_go_sdk(name):
    run_go(name)


@linux
def test_ibm_go_sdk_kubeconfig(tmp_path):
    for e in emulator(tmp_path, {"MCLE_KUBERNETES": "1"}):
        run_go("TestContainersKubeconfig", e.url)
