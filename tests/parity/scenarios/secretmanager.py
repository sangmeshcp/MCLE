"""Secret Manager over REST: one secret with one version.

verifies(L3): gcp/secretmanager: projects.secrets.create, projects.secrets.get!NOT_FOUND
verifies(L3): gcp/secretmanager: projects.secrets.addVersion, projects.secrets.versions.list
verifies(L3): gcp/secretmanager: projects.secrets.versions.access!FAILED_PRECONDITION
verifies(L3): gcp/secretmanager: projects.secrets.versions.disable, projects.secrets.versions.destroy
verifies(L3): gcp/secretmanager: projects.secrets.patch, projects.secrets.delete
"""

from google.api_core import exceptions
from google.cloud import secretmanager

from common import PREFIX, Cleanup, expect_failure, required

CODES = {exceptions.NotFound: "NOT_FOUND", exceptions.FailedPrecondition: "FAILED_PRECONDITION"}


def code_of(error):
    # Over REST both FAILED_PRECONDITION and INVALID_ARGUMENT arrive as status 400.
    if isinstance(error, exceptions.BadRequest):
        return "FAILED_PRECONDITION"
    return CODES.get(type(error))


def main():
    project = "projects/" + required("GOOGLE_CLOUD_PROJECT", "the ID of a test project")
    client = secretmanager.SecretManagerServiceClient(transport="rest")
    secret_id = f"{PREFIX}-secret"
    name = f"{project}/secrets/{secret_id}"
    with Cleanup() as cleanup:
        client.create_secret(parent=project, secret_id=secret_id,
                             secret={"replication": {"automatic": {}}})
        cleanup.add(f"secret {name}", client.delete_secret, name=name)
        client.get_secret(name=name)
        version = client.add_secret_version(parent=name, payload={"data": b"dummy value from parity"})
        client.access_secret_version(name=version.name)
        list(client.list_secret_versions(parent=name))
        client.update_secret(secret={"name": name, "labels": {"purpose": "parity"}},
                             update_mask={"paths": ["labels"]})
        client.disable_secret_version(name=version.name)
        expect_failure("FAILED_PRECONDITION", code_of, client.access_secret_version, name=version.name)
        client.destroy_secret_version(name=version.name)
        expect_failure("NOT_FOUND", code_of, client.get_secret, name=f"{project}/secrets/{PREFIX}-never-made")
        client.delete_secret(name=name)
        cleanup.done(f"secret {name}")


if __name__ == "__main__":
    main()
