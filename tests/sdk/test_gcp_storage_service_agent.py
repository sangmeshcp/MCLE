# verifies(L2): gcp/storage: projects.serviceAccount.get
"""The Cloud Storage service agent, which grants for bucket notifications are made to."""
import requests
from google.auth.credentials import AnonymousCredentials
from google.cloud import storage


def test_service_account_email(mcle):
    def email(project):
        client = storage.Client(project=project, credentials=AnonymousCredentials(),
                                client_options={"api_endpoint": mcle})
        return client.get_service_account_email()

    first = email("first")
    assert first.startswith("service-") and first.endswith("@gs-project-accounts.iam.gserviceaccount.com")
    assert email("first") == first and email("second") != first


# verifies(L1): gcp/storage: anywhereCaches.list
def test_anywhere_caches_list_is_empty(mcle):
    storage.Client(project="p", credentials=AnonymousCredentials(),
                   client_options={"api_endpoint": mcle}).create_bucket("no-caches")
    listed = requests.get(f"{mcle}/storage/v1/b/no-caches/anywhereCaches")
    assert listed.status_code == 200 and listed.json().get("items", []) == []
    assert requests.get(f"{mcle}/storage/v1/b/absent-bucket/anywhereCaches").status_code == 404
