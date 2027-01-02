# verifies(L2): aws/transfer: CreateServer, DescribeServer, UpdateServer, StartServer, StopServer, DeleteServer, ListServers
# verifies(L2): aws/transfer: CreateUser, DescribeUser, UpdateUser, DeleteUser, ListUsers, ImportSshPublicKey, DeleteSshPublicKey
# verifies(L2): aws/transfer: TagResource, UntagResource, ListTagsForResource
import base64
import struct

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

ROLE = "arn:aws:iam::000000000000:role/transfer"


def client(sandbox):
    url, sb = sandbox
    return boto3.client("transfer", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x",
                        config=Config(retries={"max_attempts": 1}))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def key(filler):
    blob = struct.pack(">I", 11) + b"ssh-ed25519" + struct.pack(">I", 32) + filler * 32
    return "ssh-ed25519 " + base64.b64encode(blob).decode() + " someone@host"


def test_servers_users_and_keys(sandbox):
    t = client(sandbox)
    sid = t.create_server(Tags=[{"Key": "a", "Value": "1"}])["ServerId"]
    server = t.describe_server(ServerId=sid)["Server"]
    assert server["State"] == "ONLINE" and server["Protocols"] == ["SFTP"] and server["UserCount"] == 0
    assert code(t.create_server, Protocols=["FTPS"]) == "InvalidRequestException"
    t.update_server(ServerId=sid, SecurityPolicyName="TransferSecurityPolicy-2024-01")
    t.stop_server(ServerId=sid)
    assert t.describe_server(ServerId=sid)["Server"]["State"] == "OFFLINE"
    t.start_server(ServerId=sid)
    assert t.list_servers()["Servers"][0]["State"] == "ONLINE"

    assert code(t.create_user, ServerId=sid, UserName="bob", Role="arn:aws:iam::000000000000:user/x") \
        == "InvalidRequestException"
    t.create_user(ServerId=sid, UserName="bob", Role=ROLE, HomeDirectory="/bucket/bob",
                  SshPublicKeyBody=key(b"a"))
    assert code(t.create_user, ServerId=sid, UserName="bob", Role=ROLE) == "ResourceExistsException"
    t.update_user(ServerId=sid, UserName="bob", HomeDirectory="/bucket/b")
    kid = t.import_ssh_public_key(ServerId=sid, UserName="bob", SshPublicKeyBody=key(b"b"))["SshPublicKeyId"]
    assert code(t.import_ssh_public_key, ServerId=sid, UserName="bob", SshPublicKeyBody="ssh-rsa abc") \
        == "InvalidRequestException"
    user = t.describe_user(ServerId=sid, UserName="bob")["User"]
    assert user["HomeDirectory"] == "/bucket/b" and len(user["SshPublicKeys"]) == 2
    t.delete_ssh_public_key(ServerId=sid, UserName="bob", SshPublicKeyId=kid)
    assert t.list_users(ServerId=sid)["Users"][0]["SshPublicKeyCount"] == 1
    for arn in (server["Arn"], user["Arn"]):
        t.tag_resource(Arn=arn, Tags=[{"Key": "b", "Value": "2"}])
        t.untag_resource(Arn=arn, TagKeys=["a"])
        assert t.list_tags_for_resource(Arn=arn)["Tags"] == [{"Key": "b", "Value": "2"}]
    t.delete_user(ServerId=sid, UserName="bob")
    assert code(t.describe_user, ServerId=sid, UserName="bob") == "ResourceNotFoundException"
    t.delete_server(ServerId=sid)
    assert code(t.describe_server, ServerId=sid) == "ResourceNotFoundException"
