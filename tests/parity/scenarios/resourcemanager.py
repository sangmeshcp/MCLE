"""IBM Cloud Resource Manager: one empty resource group.

verifies(L3): ibm/resourcemanager: create_resource_group, get_resource_group!not_found
verifies(L3): ibm/resourcemanager: update_resource_group, delete_resource_group
"""

from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceManagerV2

from common import PREFIX, Cleanup, expect_failure, required


def code_of(error):
    try:
        return error.http_response.json()["errors"][0]["code"]
    except (AttributeError, KeyError, IndexError, ValueError):
        return None


def main():
    account = required("IBMCLOUD_ACCOUNT_ID", "the ID of a test account")
    key = required("IBMCLOUD_API_KEY", "an API key of that account")
    client = ResourceManagerV2(authenticator=IAMAuthenticator(key))
    name = f"{PREFIX}-group"
    with Cleanup() as cleanup:
        group = client.create_resource_group(name=name, account_id=account).get_result()["id"]
        cleanup.add(f"resource group {name} {group}", client.delete_resource_group, id=group)
        client.get_resource_group(group)
        client.update_resource_group(group, name=f"{name}-renamed")
        expect_failure("not_found", code_of, client.get_resource_group, "f" * 32)
        client.delete_resource_group(group)
        cleanup.done(f"resource group {name} {group}")


if __name__ == "__main__":
    main()
