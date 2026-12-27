# verifies(L2): gcp/oauth2: userinfo
"""One number for a project across APIs, a grant that holds when the project is addressed by it,
and openidconnect's answer about the caller."""
import requests

from conftest import start

PROJECT = "numbered"
ADMIN = f"serviceAccount:default@mcle-project.iam.gserviceaccount.com"
AUTH = {"Authorization": "Bearer mcle"}


def test_number_names_the_same_project():
    emulator = start()
    url = next(emulator)
    try:
        project = requests.get(f"{url}/v3/projects/{PROJECT}", headers=AUTH).json()
        number = project["name"].split("/")[1]
        bucket = requests.post(f"{url}/storage/v1/b?project={PROJECT}", json={"name": "numbered-b"},
                               headers=AUTH).json()
        assert bucket["projectNumber"] == number

        policy = {"policy": {"bindings": [{"role": "roles/owner", "members": [ADMIN]}]}}
        set_policy = requests.post(f"{url}/v1/projects/{PROJECT}:setIamPolicy", json=policy, headers=AUTH)
        assert set_policy.status_code == 200, set_policy.text
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()
        compute = {"Host": "compute.googleapis.com", **AUTH}
        by_number = requests.get(f"{url}/compute/v1/projects/{number}", headers=compute)
        assert by_number.status_code == 200, by_number.text
        nobody = {"Host": "compute.googleapis.com"}
        assert requests.get(f"{url}/compute/v1/projects/{number}", headers=nobody).status_code == 403
    finally:
        next(emulator, None)


def test_userinfo(mcle):
    host = {"Host": "openidconnect.googleapis.com"}
    who = requests.get(f"{mcle}/v1/userinfo", headers={**host, **AUTH}).json()
    assert who["email"] == "default@mcle-project.iam.gserviceaccount.com" and who["email_verified"] is True
    assert requests.get(f"{mcle}/v1/userinfo", headers=host).status_code >= 400
