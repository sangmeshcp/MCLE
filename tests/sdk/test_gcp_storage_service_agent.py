# verifies(L2): gcp/storage: projects.serviceAccount.get
"""The Cloud Storage service agent, which grants for bucket notifications are made to."""
import pathlib

import httplib2
import pytest
from google.auth.credentials import AnonymousCredentials
from google.cloud import storage
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError


def test_service_account_email(mcle):
    def email(project):
        client = storage.Client(project=project, credentials=AnonymousCredentials(),
                                client_options={"api_endpoint": mcle})
        return client.get_service_account_email()

    first = email("first")
    assert first.startswith("service-") and first.endswith("@gs-project-accounts.iam.gserviceaccount.com")
    assert email("first") == first and email("second") != first


# verifies(L2): gcp/storage: anywhereCaches.list
def test_anywhere_caches_list_is_empty(mcle):
    storage.Client(project="p", credentials=AnonymousCredentials(),
                   client_options={"api_endpoint": mcle}).create_bucket("no-caches")
    doc = (pathlib.Path(__file__).resolve().parents[2] / "specs/gcp/api/storage.v1.json").read_text()
    api = build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/storage/v1/"})
    assert api.anywhereCaches().list(bucket="no-caches").execute().get("items", []) == []
    with pytest.raises(HttpError) as e:
        api.anywhereCaches().list(bucket="absent-bucket").execute()
    assert e.value.resp.status == 404
