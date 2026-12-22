# verifies(L1): gcp/monitoringv1: projects.dashboards.create, projects.dashboards.get
import requests


def test_create_keeps_a_supplied_name(mcle):
    boards = f"{mcle}/v1/projects/dash/dashboards"
    name = "projects/dash/dashboards/mine"
    made = requests.post(boards, json={"name": name, "displayName": "d"})
    assert made.status_code == 200 and made.json()["name"] == name, made.text
    assert requests.get(f"{mcle}/v1/{name}").json()["displayName"] == "d"
    assert requests.post(boards, json={"name": name, "displayName": "d"}).status_code == 409
    generated = requests.post(boards, json={"displayName": "other"}).json()["name"]
    assert generated.startswith("projects/dash/dashboards/") and generated != name
