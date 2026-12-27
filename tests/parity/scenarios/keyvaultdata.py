"""Key Vault: one secret and one software EC key in a vault you already have.

verifies(L3): azure/keyvaultdata: SetSecret, GetCurrentSecret!SecretNotFound, GetSecretVersions
verifies(L3): azure/keyvaultdata: UpdateCurrentSecret, DeleteSecret, PurgeDeletedSecret
verifies(L3): azure/keyvaultdata: CreateKey, GetCurrentKey!KeyNotFound, GetKeyVersions
verifies(L3): azure/keyvaultdata: UpdateCurrentKey, DeleteKey, PurgeDeletedKey
"""

import os
import time

from azure.identity import DefaultAzureCredential
from azure.keyvault.keys import KeyClient
from azure.keyvault.secrets import SecretClient

from common import PREFIX, Cleanup, expect_failure, required

# A deletion takes a while to reach the list of deleted objects, which a purge needs.
SETTLE = float(os.environ.get("PARITY_SETTLE_SECONDS", "30"))


def code_of(error):
    return getattr(getattr(error, "error", None), "code", None)


def delete_then_purge(cleanup, what, name, delete, purge):
    """Removes exactly `name`, softly and then for good."""
    poller = delete(name)
    cleanup.done(what)
    cleanup.add(f"deleted {what}", purge, name=name)
    time.sleep(SETTLE)
    poller.wait()
    purge(name)
    cleanup.done(f"deleted {what}")


def main():
    vault = required("AZURE_KEYVAULT_URL", "the URL of a test vault, such as https://name.vault.azure.net")
    credential = DefaultAzureCredential()
    secrets = SecretClient(vault, credential)
    keys = KeyClient(vault, credential)

    def remove(begin_delete, purge):
        def call(name):
            begin_delete(name).wait()
            time.sleep(SETTLE)
            purge(name)
        return call

    with Cleanup() as cleanup:
        name = f"{PREFIX}-secret"
        secrets.set_secret(name, "dummy value from parity", content_type="text/plain")
        cleanup.add(f"secret {name}", remove(secrets.begin_delete_secret, secrets.purge_deleted_secret),
                    name=name)
        secrets.get_secret(name)
        list(secrets.list_properties_of_secret_versions(name))
        secrets.update_secret_properties(name, tags={"purpose": "parity"})
        expect_failure("SecretNotFound", code_of, secrets.get_secret, f"{PREFIX}-never-made")
        delete_then_purge(cleanup, f"secret {name}", name, secrets.begin_delete_secret,
                          secrets.purge_deleted_secret)

        name = f"{PREFIX}-key"
        keys.create_ec_key(name)
        cleanup.add(f"key {name}", remove(keys.begin_delete_key, keys.purge_deleted_key), name=name)
        keys.get_key(name)
        list(keys.list_properties_of_key_versions(name))
        keys.update_key_properties(name, tags={"purpose": "parity"})
        expect_failure("KeyNotFound", code_of, keys.get_key, f"{PREFIX}-never-made")
        delete_then_purge(cleanup, f"key {name}", name, keys.begin_delete_key, keys.purge_deleted_key)


if __name__ == "__main__":
    main()
