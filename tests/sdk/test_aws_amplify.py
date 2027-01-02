# verifies(L2): aws/amplify: CreateApp, GetApp, ListApps, UpdateApp, DeleteApp, CreateBranch, GetBranch
# verifies(L2): aws/amplify: ListBranches, UpdateBranch, DeleteBranch, CreateBackendEnvironment
# verifies(L2): aws/amplify: GetBackendEnvironment, ListBackendEnvironments, DeleteBackendEnvironment
# verifies(L2): aws/amplify: CreateWebhook, GetWebhook, ListWebhooks, UpdateWebhook, DeleteWebhook
# verifies(L2): aws/amplify: ListTagsForResource, TagResource, UntagResource
# verifies(L1): aws/amplify: TriggerWebhook
"""Amplify Hosting records over boto3."""
import urllib.error
import urllib.request

import pytest
from botocore.exceptions import ClientError

from test_aws_iam_resources import client


def fails(code, call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    assert e.value.response["Error"]["Code"] == code


def test_apps_branches_and_webhooks(mcle):
    amplify = client(mcle, "amplify")
    app = amplify.create_app(name="site", environmentVariables={"A": "1"}, tags={"team": "a"})["app"]
    app_id = app["appId"]
    assert app["platform"] == "WEB" and app["defaultDomain"].startswith(app_id)
    fails("BadRequestException", amplify.create_app, name="x", enableBasicAuth=True)
    assert amplify.update_app(appId=app_id, description="d")["app"]["description"] == "d"
    assert [a["appId"] for a in amplify.list_apps()["apps"]] == [app_id]

    branch = amplify.create_branch(appId=app_id, branchName="feature/login", stage="BETA")["branch"]
    assert branch["stage"] == "BETA" and branch["totalNumberOfJobs"] == "0"
    amplify.update_branch(appId=app_id, branchName="feature/login", framework="React")
    assert amplify.get_branch(appId=app_id, branchName="feature/login")["branch"]["framework"] == "React"
    assert len(amplify.list_branches(appId=app_id)["branches"]) == 1

    amplify.create_backend_environment(appId=app_id, environmentName="dev", stackName="s")
    got = amplify.get_backend_environment(appId=app_id, environmentName="dev")["backendEnvironment"]
    assert got["stackName"] == "s"
    assert len(amplify.list_backend_environments(appId=app_id)["backendEnvironments"]) == 1
    amplify.delete_backend_environment(appId=app_id, environmentName="dev")

    hook = amplify.create_webhook(appId=app_id, branchName="feature/login")["webhook"]
    amplify.update_webhook(webhookId=hook["webhookId"], description="ci")
    assert amplify.get_webhook(webhookId=hook["webhookId"])["webhook"]["description"] == "ci"
    assert len(amplify.list_webhooks(appId=app_id)["webhooks"]) == 1
    with pytest.raises(urllib.error.HTTPError) as e:
        urllib.request.urlopen(urllib.request.Request(hook["webhookUrl"], data=b"{}", method="POST"))
    assert e.value.code == 501

    arn = app["appArn"]
    amplify.tag_resource(resourceArn=arn, tags={"env": "t"})
    amplify.untag_resource(resourceArn=arn, tagKeys=["team"])
    assert amplify.list_tags_for_resource(resourceArn=arn)["tags"] == {"env": "t"}

    amplify.delete_webhook(webhookId=hook["webhookId"])
    amplify.delete_branch(appId=app_id, branchName="feature/login")
    fails("NotFoundException", amplify.get_branch, appId=app_id, branchName="feature/login")
    amplify.delete_app(appId=app_id)
    fails("NotFoundException", amplify.get_app, appId=app_id)
