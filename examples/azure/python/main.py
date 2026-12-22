"""Queue message -> Azure Function (HTTP trigger) -> blob, against MCLE.

Azure Functions run HTTP triggers only in MCLE, so this program reads the queue and calls
the function itself.

Run: mcle run --strict=L2 -- python main.py
"""

import io
import os
import zipfile

import requests
from azure.identity import ClientSecretCredential
from azure.mgmt.storage import StorageManagementClient
from azure.mgmt.web import WebSiteManagementClient
from azure.storage.blob import BlobServiceClient
from azure.storage.queue import QueueServiceClient

FUNCTION_APP = '''
import azure.functions as func

app = func.FunctionApp(http_auth_level=func.AuthLevel.ANONYMOUS)

@app.route(route="shout", methods=["POST"])
def shout(req: func.HttpRequest) -> func.HttpResponse:
    return func.HttpResponse(req.get_body().decode().upper())
'''


def main():
    endpoint = os.environ["MCLE_ENDPOINT"]
    credential = ClientSecretCredential(
        os.environ["AZURE_TENANT_ID"], os.environ["AZURE_CLIENT_ID"], os.environ["AZURE_CLIENT_SECRET"],
        authority=os.environ["AZURE_AUTHORITY_HOST"], disable_instance_discovery=True)
    arm = dict(base_url=os.environ["AZURE_RESOURCE_MANAGER_ENDPOINT"],
               credential_scopes=["https://management.azure.com/.default"])
    subscription = os.environ["AZURE_SUBSCRIPTION_ID"]
    storage = StorageManagementClient(credential, subscription, **arm)
    web = WebSiteManagementClient(credential, subscription, **arm)

    storage.storage_accounts.begin_create("demo", "mcledemoacct", {
        "location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}).result()
    key = storage.storage_accounts.list_keys("demo", "mcledemoacct").as_dict()["keys"][0]["value"]

    # The data-plane clients keep Azure's host names; MCLE is their HTTP proxy.
    account = dict(credential={"account_name": "mcledemoacct", "account_key": key}, proxies={"http": endpoint})
    queues = QueueServiceClient("http://mcledemoacct.queue.core.windows.net", **account)
    blobs = BlobServiceClient("http://mcledemoacct.blob.core.windows.net", **account)
    queue = queues.create_queue("jobs")
    # The container is created through Resource Manager: MCLE has no data-plane Create Container.
    storage.blob_containers.create("demo", "mcledemoacct", "results", {})
    container = blobs.get_container_client("results")

    web.web_apps.begin_create_or_update("demo", "mcle-demo-fn",
                                        {"location": "eastus", "kind": "functionapp,linux"}).result()
    web.web_apps.update_application_settings(
        "demo", "mcle-demo-fn", {"properties": {"FUNCTIONS_WORKER_RUNTIME": "python"}})
    package = io.BytesIO()
    with zipfile.ZipFile(package, "w") as archive:
        archive.writestr("function_app.py", FUNCTION_APP)
        archive.writestr("host.json", '{"version": "2.0"}')
    requests.post("http://mcle-demo-fn.scm.azurewebsites.net/api/zipdeploy", data=package.getvalue(),
                  proxies={"http": endpoint}, timeout=30).raise_for_status()

    queue.send_message("hello")
    for message in queue.receive_messages():
        response = requests.post("http://mcle-demo-fn.azurewebsites.net/api/shout", data=message.content,
                                 proxies={"http": endpoint}, timeout=30)
        response.raise_for_status()
        container.upload_blob("result.txt", response.content)
        queue.delete_message(message)

    result = container.download_blob("result.txt").readall()
    assert result == b"HELLO", result
    print("azure/python: OK")


if __name__ == "__main__":
    main()
