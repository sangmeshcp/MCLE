# Sub-resource ("attribute") operations Terraform reads and writes.
# verifies(L1): aws/s3: PutBucketPolicy, GetBucketPolicy, DeleteBucketPolicy, PutBucketTagging, GetBucketTagging, DeleteBucketTagging
# verifies(L1): aws/s3: PutBucketVersioning, GetBucketVersioning, PutPublicAccessBlock, GetPublicAccessBlock, DeletePublicAccessBlock
# verifies(L1): aws/s3: PutBucketEncryption, GetBucketEncryption, DeleteBucketEncryption, PutBucketCors, GetBucketCors, DeleteBucketCors
# verifies(L1): aws/s3: PutBucketWebsite, GetBucketWebsite, DeleteBucketWebsite, PutBucketLifecycleConfiguration, GetBucketLifecycleConfiguration, DeleteBucketLifecycle
# verifies(L1): aws/s3: PutBucketReplication, GetBucketReplication, DeleteBucketReplication, PutObjectLockConfiguration, GetObjectLockConfiguration
# verifies(L1): aws/s3: PutBucketAccelerateConfiguration, GetBucketAccelerateConfiguration, PutBucketRequestPayment, GetBucketRequestPayment
# verifies(L1): aws/s3: PutBucketLogging, GetBucketLogging, PutBucketOwnershipControls, GetBucketOwnershipControls, DeleteBucketOwnershipControls
# verifies(L1): aws/s3: PutBucketAcl, GetBucketAcl, GetBucketLocation
# verifies(L1): aws/s3: PutObject, CopyObject, GetObject, HeadObject, DeleteObject, GetObjectTagging, PutObjectTagging, DeleteObjectTagging, ListObjectsV2, ListObjects
# verifies(L1): aws/sns: SetTopicAttributes, TagResource, ListTagsForResource, SetSubscriptionAttributes, Subscribe, GetSubscriptionAttributes, Unsubscribe, ListSubscriptions, ListSubscriptionsByTopic
# verifies(L1): aws/secretsmanager: PutResourcePolicy, GetResourcePolicy, DeleteResourcePolicy
# verifies(L2): aws/iam: ListPolicyVersions, ListEntitiesForPolicy, ListGroupsForUser, ListSSHPublicKeys, ListServiceSpecificCredentials, ListSigningCertificates, ListMFADevices, GetLoginProfile, DeleteLoginProfile
# verifies(L2): aws/iam: CreateOpenIDConnectProvider, GetOpenIDConnectProvider, ListOpenIDConnectProviders, ListOpenIDConnectProviderTags, DeleteOpenIDConnectProvider
# verifies(L2): aws/iam: CreateInstanceProfile, GetInstanceProfile, ListInstanceProfiles, DeleteInstanceProfile, AddRoleToInstanceProfile, RemoveRoleFromInstanceProfile, ListInstanceProfilesForRole
import json

import boto3
import pytest
from botocore.exceptions import ClientError


def client(url, name, key):
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id=key, aws_secret_access_key="x")


def code(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["Error"]["Code"]


def test_s3_bucket_attributes(sandbox):
    url, sb = sandbox
    s3 = client(url, "s3", sb["access_key"])
    s3.create_bucket(Bucket="attrs")
    B = {"Bucket": "attrs"}

    policy = json.dumps({"Version": "2012-10-17", "Statement": [{"Effect": "Deny", "Principal": "*", "Action": "s3:*", "Resource": "arn:aws:s3:::attrs/*"}]})
    assert code(s3.get_bucket_policy, **B) == "NoSuchBucketPolicy"
    s3.put_bucket_policy(Policy=policy, **B)
    assert json.loads(s3.get_bucket_policy(**B)["Policy"]) == json.loads(policy)
    s3.delete_bucket_policy(**B)
    assert code(s3.get_bucket_policy, **B) == "NoSuchBucketPolicy"

    assert code(s3.get_bucket_tagging, **B) == "NoSuchTagSet"
    s3.put_bucket_tagging(Tagging={"TagSet": [{"Key": "a", "Value": "1"}, {"Key": "b", "Value": "2"}]}, **B)
    assert s3.get_bucket_tagging(**B)["TagSet"] == [{"Key": "a", "Value": "1"}, {"Key": "b", "Value": "2"}]
    s3.put_bucket_tagging(Tagging={"TagSet": [{"Key": "only", "Value": "x"}]}, **B)
    assert s3.get_bucket_tagging(**B)["TagSet"] == [{"Key": "only", "Value": "x"}]
    s3.delete_bucket_tagging(**B)
    assert code(s3.get_bucket_tagging, **B) == "NoSuchTagSet"

    assert "Status" not in s3.get_bucket_versioning(**B)
    s3.put_bucket_versioning(VersioningConfiguration={"Status": "Enabled"}, **B)
    assert s3.get_bucket_versioning(**B)["Status"] == "Enabled"

    pab = {"BlockPublicAcls": True, "IgnorePublicAcls": True, "BlockPublicPolicy": False, "RestrictPublicBuckets": True}
    assert code(s3.get_public_access_block, **B) == "NoSuchPublicAccessBlockConfiguration"
    s3.put_public_access_block(PublicAccessBlockConfiguration=pab, **B)
    assert s3.get_public_access_block(**B)["PublicAccessBlockConfiguration"] == pab
    s3.delete_public_access_block(**B)

    rule = s3.get_bucket_encryption(**B)["ServerSideEncryptionConfiguration"]["Rules"][0]
    assert rule["ApplyServerSideEncryptionByDefault"]["SSEAlgorithm"] == "AES256"
    s3.put_bucket_encryption(ServerSideEncryptionConfiguration={"Rules": [{"ApplyServerSideEncryptionByDefault": {"SSEAlgorithm": "aws:kms", "KMSMasterKeyID": "k1"}, "BucketKeyEnabled": True}]}, **B)
    rule = s3.get_bucket_encryption(**B)["ServerSideEncryptionConfiguration"]["Rules"][0]
    assert rule["ApplyServerSideEncryptionByDefault"] == {"SSEAlgorithm": "aws:kms", "KMSMasterKeyID": "k1"} and rule["BucketKeyEnabled"] is True
    s3.delete_bucket_encryption(**B)

    assert code(s3.get_bucket_cors, **B) == "NoSuchCORSConfiguration"
    s3.put_bucket_cors(CORSConfiguration={"CORSRules": [{"AllowedMethods": ["GET", "PUT"], "AllowedOrigins": ["*"]}]}, **B)
    assert s3.get_bucket_cors(**B)["CORSRules"][0]["AllowedMethods"] == ["GET", "PUT"]
    s3.delete_bucket_cors(**B)
    assert code(s3.get_bucket_cors, **B) == "NoSuchCORSConfiguration"

    assert code(s3.get_bucket_website, **B) == "NoSuchWebsiteConfiguration"
    s3.put_bucket_website(WebsiteConfiguration={"IndexDocument": {"Suffix": "index.html"}}, **B)
    assert s3.get_bucket_website(**B)["IndexDocument"] == {"Suffix": "index.html"}
    s3.delete_bucket_website(**B)

    assert code(s3.get_bucket_lifecycle_configuration, **B) == "NoSuchLifecycleConfiguration"
    s3.put_bucket_lifecycle_configuration(LifecycleConfiguration={"Rules": [{"ID": "expire", "Status": "Enabled", "Filter": {"Prefix": "tmp/"}, "Expiration": {"Days": 7}}]}, **B)
    assert s3.get_bucket_lifecycle_configuration(**B)["Rules"][0]["Expiration"] == {"Days": 7}
    s3.delete_bucket_lifecycle(**B)

    assert code(s3.get_bucket_replication, **B) == "ReplicationConfigurationNotFoundError"
    s3.put_bucket_replication(ReplicationConfiguration={"Role": "arn:aws:iam::000000000000:role/r", "Rules": [
        {"ID": "r1", "Status": "Enabled", "Priority": 1, "Filter": {}, "DeleteMarkerReplication": {"Status": "Disabled"},
         "Destination": {"Bucket": "arn:aws:s3:::dst"}}]}, **B)
    assert s3.get_bucket_replication(**B)["ReplicationConfiguration"]["Rules"][0]["Destination"]["Bucket"] == "arn:aws:s3:::dst"
    s3.delete_bucket_replication(**B)

    assert code(s3.get_object_lock_configuration, **B) == "ObjectLockConfigurationNotFoundError"
    s3.put_object_lock_configuration(ObjectLockConfiguration={"ObjectLockEnabled": "Enabled"}, **B)
    assert s3.get_object_lock_configuration(**B)["ObjectLockConfiguration"]["ObjectLockEnabled"] == "Enabled"

    assert "Status" not in s3.get_bucket_accelerate_configuration(**B)
    s3.put_bucket_accelerate_configuration(AccelerateConfiguration={"Status": "Enabled"}, **B)
    assert s3.get_bucket_accelerate_configuration(**B)["Status"] == "Enabled"
    assert s3.get_bucket_request_payment(**B)["Payer"] == "BucketOwner"
    s3.put_bucket_request_payment(RequestPaymentConfiguration={"Payer": "Requester"}, **B)
    assert s3.get_bucket_request_payment(**B)["Payer"] == "Requester"
    assert "LoggingEnabled" not in s3.get_bucket_logging(**B)
    s3.create_bucket(Bucket="attrs-logs")
    s3.put_bucket_logging(BucketLoggingStatus={"LoggingEnabled": {"TargetBucket": "attrs-logs", "TargetPrefix": "attrs/"}}, **B)
    assert s3.get_bucket_logging(**B)["LoggingEnabled"]["TargetBucket"] == "attrs-logs"

    assert code(s3.get_bucket_ownership_controls, **B) == "OwnershipControlsNotFoundError"
    s3.put_bucket_ownership_controls(OwnershipControls={"Rules": [{"ObjectOwnership": "BucketOwnerEnforced"}]}, **B)
    assert s3.get_bucket_ownership_controls(**B)["OwnershipControls"]["Rules"] == [{"ObjectOwnership": "BucketOwnerEnforced"}]
    s3.delete_bucket_ownership_controls(**B)

    acl = s3.get_bucket_acl(**B)
    assert acl["Grants"][0]["Permission"] == "FULL_CONTROL" and acl["Grants"][0]["Grantee"]["Type"] == "CanonicalUser"
    s3.put_bucket_acl(AccessControlPolicy={"Owner": acl["Owner"], "Grants": [{"Grantee": {"Type": "CanonicalUser", "ID": acl["Owner"]["ID"]}, "Permission": "READ"}]}, **B)
    assert s3.get_bucket_acl(**B)["Grants"][0]["Permission"] == "READ"
    assert s3.get_bucket_location(**B).get("LocationConstraint") is None
    assert code(s3.get_bucket_policy, Bucket="missing") == "NoSuchBucket"


def test_sns_secrets_and_instance_profiles(sandbox):
    url, sb = sandbox
    sns = client(url, "sns", sb["access_key"])
    arn = sns.create_topic(Name="attr-topic", Tags=[{"Key": "a", "Value": "1"}])["TopicArn"]
    sns.set_topic_attributes(TopicArn=arn, AttributeName="DisplayName", AttributeValue="Shown")
    attrs = sns.get_topic_attributes(TopicArn=arn)["Attributes"]
    assert attrs["DisplayName"] == "Shown" and json.loads(attrs["Policy"])["Version"] == "2008-10-17"
    assert sns.list_tags_for_resource(ResourceArn=arn)["Tags"] == [{"Key": "a", "Value": "1"}]
    sns.tag_resource(ResourceArn=arn, Tags=[{"Key": "b", "Value": "2"}])
    tags = sns.list_tags_for_resource(ResourceArn=arn)["Tags"]
    assert sorted((t["Key"], t["Value"]) for t in tags) == [("a", "1"), ("b", "2")]

    sm = client(url, "secretsmanager", sb["access_key"])
    sm.create_secret(Name="attr-secret", SecretString="x")
    assert "ResourcePolicy" not in sm.get_resource_policy(SecretId="attr-secret")
    doc = json.dumps({"Version": "2012-10-17", "Statement": []})
    sm.put_resource_policy(SecretId="attr-secret", ResourcePolicy=doc)
    assert sm.get_resource_policy(SecretId="attr-secret")["ResourcePolicy"] == doc
    sm.delete_resource_policy(SecretId="attr-secret")
    assert "ResourcePolicy" not in sm.get_resource_policy(SecretId="attr-secret")

    iam = client(url, "iam", sb["access_key"])
    iam.create_role(RoleName="ip-role", AssumeRolePolicyDocument="{}")
    p = iam.create_instance_profile(InstanceProfileName="ip")["InstanceProfile"]
    assert p["Arn"] == "arn:aws:iam::000000000000:instance-profile/ip" and p["Roles"] == []
    iam.add_role_to_instance_profile(InstanceProfileName="ip", RoleName="ip-role")
    assert code(iam.add_role_to_instance_profile, InstanceProfileName="ip", RoleName="ip-role") == "LimitExceeded"
    assert [r["RoleName"] for r in iam.get_instance_profile(InstanceProfileName="ip")["InstanceProfile"]["Roles"]] == ["ip-role"]
    assert [x["InstanceProfileName"] for x in iam.list_instance_profiles_for_role(RoleName="ip-role")["InstanceProfiles"]] == ["ip"]
    assert [x["InstanceProfileName"] for x in iam.list_instance_profiles()["InstanceProfiles"]] == ["ip"]
    iam.remove_role_from_instance_profile(InstanceProfileName="ip", RoleName="ip-role")
    assert iam.list_instance_profiles_for_role(RoleName="ip-role")["InstanceProfiles"] == []
    iam.delete_instance_profile(InstanceProfileName="ip")
    assert code(iam.get_instance_profile, InstanceProfileName="ip") == "NoSuchEntity"


def test_iam_cleanup_listings(sandbox):
    url, sb = sandbox
    iam = client(url, "iam", sb["access_key"])
    iam.create_user(UserName="u")
    iam.create_role(RoleName="r", AssumeRolePolicyDocument="{}")
    arn = iam.create_policy(PolicyName="p", PolicyDocument='{"Version":"2012-10-17","Statement":[]}')["Policy"]["Arn"]
    iam.attach_role_policy(RoleName="r", PolicyArn=arn)
    iam.attach_user_policy(UserName="u", PolicyArn=arn)
    versions = iam.list_policy_versions(PolicyArn=arn)["Versions"]
    assert [(v["VersionId"], v["IsDefaultVersion"]) for v in versions] == [("v1", True)]
    ents = iam.list_entities_for_policy(PolicyArn=arn)
    assert [r["RoleName"] for r in ents["PolicyRoles"]] == ["r"] and [u["UserName"] for u in ents["PolicyUsers"]] == ["u"]
    assert iam.list_groups_for_user(UserName="u")["Groups"] == []
    assert iam.list_ssh_public_keys(UserName="u")["SSHPublicKeys"] == []
    assert iam.list_service_specific_credentials(UserName="u")["ServiceSpecificCredentials"] == []
    assert iam.list_signing_certificates(UserName="u")["Certificates"] == []
    assert iam.list_mfa_devices(UserName="u")["MFADevices"] == []
    assert code(iam.get_login_profile, UserName="u") == "NoSuchEntity"
    assert code(iam.delete_login_profile, UserName="u") == "NoSuchEntity"


def test_s3_objects(sandbox):
    url, sb = sandbox
    s3 = client(url, "s3", sb["access_key"])
    s3.create_bucket(Bucket="objs")
    put = s3.put_object(Bucket="objs", Key="dir/a.xml", Body=b"<not>xml for us</not>", ContentType="text/xml",
                        Metadata={"owner": "ci"}, Tagging="env=test&team=x")
    assert put["ETag"] == '"%s"' % __import__("hashlib").md5(b"<not>xml for us</not>").hexdigest()
    got = s3.get_object(Bucket="objs", Key="dir/a.xml")
    assert got["Body"].read() == b"<not>xml for us</not>" and got["ContentType"] == "text/xml"
    assert got["Metadata"] == {"owner": "ci"} and got["TagCount"] == 2
    head = s3.head_object(Bucket="objs", Key="dir/a.xml")
    assert head["ContentLength"] == len(b"<not>xml for us</not>") and head["ETag"] == put["ETag"]
    assert s3.get_object_tagging(Bucket="objs", Key="dir/a.xml")["TagSet"] == [{"Key": "env", "Value": "test"}, {"Key": "team", "Value": "x"}]
    s3.put_object_tagging(Bucket="objs", Key="dir/a.xml", Tagging={"TagSet": [{"Key": "k", "Value": "v"}]})
    assert s3.get_object_tagging(Bucket="objs", Key="dir/a.xml")["TagSet"] == [{"Key": "k", "Value": "v"}]
    s3.delete_object_tagging(Bucket="objs", Key="dir/a.xml")
    s3.copy_object(Bucket="objs", Key="b.xml", CopySource={"Bucket": "objs", "Key": "dir/a.xml"})
    assert s3.get_object(Bucket="objs", Key="b.xml")["Metadata"] == {"owner": "ci"}
    assert [o["Key"] for o in s3.list_objects_v2(Bucket="objs")["Contents"]] == ["b.xml", "dir/a.xml"]
    assert [o["Key"] for o in s3.list_objects(Bucket="objs", Prefix="dir/")["Contents"]] == ["dir/a.xml"]
    assert code(s3.delete_bucket, Bucket="objs") == "BucketNotEmpty"
    s3.delete_object(Bucket="objs", Key="dir/a.xml")
    s3.delete_object(Bucket="objs", Key="b.xml")
    assert code(s3.get_object, Bucket="objs", Key="b.xml") == "NoSuchKey"
    s3.delete_bucket(Bucket="objs")


def test_sns_subscriptions(sandbox):
    url, sb = sandbox
    sns = client(url, "sns", sb["access_key"])
    topic = sns.create_topic(Name="subs")["TopicArn"]
    arn = sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint="arn:aws:sqs:us-east-1:000000000000:q", ReturnSubscriptionArn=True)["SubscriptionArn"]
    assert arn.startswith(topic + ":")
    sns.set_subscription_attributes(SubscriptionArn=arn, AttributeName="RawMessageDelivery", AttributeValue="true")
    attrs = sns.get_subscription_attributes(SubscriptionArn=arn)["Attributes"]
    assert attrs["RawMessageDelivery"] == "true" and attrs["TopicArn"] == topic and attrs["Protocol"] == "sqs"
    assert [s["SubscriptionArn"] for s in sns.list_subscriptions_by_topic(TopicArn=topic)["Subscriptions"]] == [arn]
    assert [s["SubscriptionArn"] for s in sns.list_subscriptions()["Subscriptions"]] == [arn]
    sns.unsubscribe(SubscriptionArn=arn)
    assert code(sns.get_subscription_attributes, SubscriptionArn=arn) == "NotFound"


def test_iam_oidc_providers(sandbox):
    url, sb = sandbox
    iam = client(url, "iam", sb["access_key"])
    arn = iam.create_open_id_connect_provider(Url="https://token.actions.githubusercontent.com", ClientIDList=["sts.amazonaws.com"],
                                              ThumbprintList=["6938fd4d98bab03faadb97b34396831e3780aea1"], Tags=[{"Key": "ci", "Value": "gh"}])["OpenIDConnectProviderArn"]
    assert arn == "arn:aws:iam::000000000000:oidc-provider/token.actions.githubusercontent.com"
    p = iam.get_open_id_connect_provider(OpenIDConnectProviderArn=arn)
    assert p["ClientIDList"] == ["sts.amazonaws.com"] and p["Url"] == "https://token.actions.githubusercontent.com"
    assert [x["Arn"] for x in iam.list_open_id_connect_providers()["OpenIDConnectProviderList"]] == [arn]
    assert iam.list_open_id_connect_provider_tags(OpenIDConnectProviderArn=arn)["Tags"] == [{"Key": "ci", "Value": "gh"}]
    assert code(iam.create_open_id_connect_provider, Url="https://token.actions.githubusercontent.com", ThumbprintList=[]) == "EntityAlreadyExists"
    iam.delete_open_id_connect_provider(OpenIDConnectProviderArn=arn)
    assert code(iam.get_open_id_connect_provider, OpenIDConnectProviderArn=arn) == "NoSuchEntity"
