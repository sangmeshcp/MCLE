# verifies(L2): aws/ses:CreateReceiptRuleSet,CloneReceiptRuleSet,DeleteReceiptRuleSet,DescribeReceiptRuleSet,DescribeActiveReceiptRuleSet
# verifies(L2): aws/ses:SetActiveReceiptRuleSet,ListReceiptRuleSets,CreateReceiptRule,UpdateReceiptRule,DeleteReceiptRule
# verifies(L2): aws/ses:SetReceiptRulePosition,DescribeReceiptRule,ReorderReceiptRuleSet,CreateReceiptFilter,DeleteReceiptFilter,ListReceiptFilters
# verifies(L2): aws/ses:VerifyDomainDkim,SetIdentityDkimEnabled,GetIdentityDkimAttributes,SetIdentityMailFromDomain
# verifies(L2): aws/ses:GetIdentityMailFromDomainAttributes,SetIdentityNotificationTopic,SetIdentityFeedbackForwardingEnabled
# verifies(L2): aws/ses:SetIdentityHeadersInNotificationsEnabled,GetIdentityNotificationAttributes,PutIdentityPolicy
# verifies(L2): aws/ses:DeleteIdentityPolicy,ListIdentityPolicies,GetIdentityPolicies,GetAccountSendingEnabled,GetSendStatistics
# verifies(L2): aws/ses:CreateConfigurationSet,ListConfigurationSets,DeleteConfigurationSet,DescribeConfigurationSet
# verifies(L2): aws/ses:UpdateConfigurationSetSendingEnabled,CreateConfigurationSetEventDestination
# verifies(L2): aws/ses:UpdateConfigurationSetEventDestination,DeleteConfigurationSetEventDestination
# verifies(L2): aws/sesv2:PutEmailIdentityConfigurationSetAttributes,PutEmailIdentityDkimAttributes
# verifies(L2): aws/sesv2:PutEmailIdentityFeedbackAttributes,PutEmailIdentityDkimSigningAttributes,PutEmailIdentityMailFromAttributes
# verifies(L2): aws/sesv2:PutConfigurationSetSendingOptions,SendBulkEmail,ListContactLists,CreateContactList,GetContactList
# verifies(L2): aws/sesv2:UpdateContactList,DeleteContactList,CreateContact,GetContact,UpdateContact,DeleteContact,ListContacts
# verifies(L2): aws/sesv2:CreateDedicatedIpPool,GetDedicatedIpPool,ListDedicatedIpPools,DeleteDedicatedIpPool,PutDedicatedIpPoolScalingAttributes
import uuid

from test_aws_cognito import client, error, url  # noqa: F401
from test_aws_iam_resources import user


def test_receipt_rules_and_identity_settings(mcle):
    ses = client(mcle, "ses")
    name, copy = f"s{uuid.uuid4().hex[:8]}", f"c{uuid.uuid4().hex[:8]}"
    ses.create_receipt_rule_set(RuleSetName=name)
    assert error(ses.create_receipt_rule_set, RuleSetName=name) == "AlreadyExists"
    rule = {"Name": "a", "Enabled": True, "Recipients": ["x@example.com"],
            "Actions": [{"StopAction": {"Scope": "RuleSet"}}]}
    ses.create_receipt_rule(RuleSetName=name, Rule=rule)
    ses.create_receipt_rule(RuleSetName=name, Rule={"Name": "b"}, After="a")
    ses.create_receipt_rule(RuleSetName=name, Rule={"Name": "c"})

    def order(which=name):
        return [r["Name"] for r in ses.describe_receipt_rule_set(RuleSetName=which)["Rules"]]

    assert order() == ["c", "a", "b"]
    ses.set_receipt_rule_position(RuleSetName=name, RuleName="c", After="b")
    assert order() == ["a", "b", "c"]
    ses.reorder_receipt_rule_set(RuleSetName=name, RuleNames=["b", "a", "c"])
    assert order() == ["b", "a", "c"]
    ses.update_receipt_rule(RuleSetName=name, Rule={"Name": "a", "TlsPolicy": "Require"})
    assert ses.describe_receipt_rule(RuleSetName=name, RuleName="a")["Rule"]["TlsPolicy"] == "Require"
    ses.delete_receipt_rule(RuleSetName=name, RuleName="b")
    ses.clone_receipt_rule_set(RuleSetName=copy, OriginalRuleSetName=name)
    assert order(copy) == ["a", "c"]
    ses.set_active_receipt_rule_set(RuleSetName=name)
    assert ses.describe_active_receipt_rule_set()["Metadata"]["Name"] == name
    assert error(ses.delete_receipt_rule_set, RuleSetName=name) == "CannotDelete"
    ses.set_active_receipt_rule_set()
    ses.delete_receipt_rule_set(RuleSetName=name)
    assert name not in [s["Name"] for s in ses.list_receipt_rule_sets()["RuleSets"]]
    ses.create_receipt_filter(Filter={"Name": copy, "IpFilter": {"Policy": "Block", "Cidr": "10.0.0.1"}})
    assert copy in [f["Name"] for f in ses.list_receipt_filters()["Filters"]]
    ses.delete_receipt_filter(FilterName=copy)

    domain = f"{uuid.uuid4().hex[:8]}.example.com"
    tokens = ses.verify_domain_dkim(Domain=domain)["DkimTokens"]
    assert len(tokens) == 3
    dkim = ses.get_identity_dkim_attributes(Identities=[domain])["DkimAttributes"][domain]
    assert dkim["DkimEnabled"] is True and dkim["DkimTokens"] == tokens
    ses.set_identity_dkim_enabled(Identity=domain, DkimEnabled=False)
    assert ses.get_identity_dkim_attributes(Identities=[domain])["DkimAttributes"][domain]["DkimEnabled"] is False
    ses.set_identity_mail_from_domain(Identity=domain, MailFromDomain=f"bounce.{domain}")
    got = ses.get_identity_mail_from_domain_attributes(Identities=[domain])["MailFromDomainAttributes"][domain]
    assert got["MailFromDomain"] == f"bounce.{domain}"
    ses.set_identity_feedback_forwarding_enabled(Identity=domain, ForwardingEnabled=False)
    ses.set_identity_headers_in_notifications_enabled(Identity=domain, NotificationType="Bounce", Enabled=True)
    ses.set_identity_notification_topic(Identity=domain, NotificationType="Bounce")
    note = ses.get_identity_notification_attributes(Identities=[domain])["NotificationAttributes"][domain]
    assert note["ForwardingEnabled"] is False and note["HeadersInBounceNotificationsEnabled"] is True
    ses.put_identity_policy(Identity=domain, PolicyName="p", Policy="{}")
    assert ses.list_identity_policies(Identity=domain)["PolicyNames"] == ["p"]
    assert ses.get_identity_policies(Identity=domain, PolicyNames=["p"])["Policies"] == {"p": "{}"}
    ses.delete_identity_policy(Identity=domain, PolicyName="p")
    assert ses.get_account_sending_enabled()["Enabled"] is True
    assert ses.get_send_statistics()["SendDataPoints"] == []

    ses.create_configuration_set(ConfigurationSet={"Name": name})
    destination = {"Name": "d", "Enabled": True, "MatchingEventTypes": ["send", "bounce"],
                   "SNSDestination": {"TopicARN": "arn:aws:sns:us-east-1:000000000000:t"}}
    ses.create_configuration_set_event_destination(ConfigurationSetName=name, EventDestination=destination)
    ses.update_configuration_set_event_destination(
        ConfigurationSetName=name, EventDestination={**destination, "Enabled": False})
    ses.update_configuration_set_sending_enabled(ConfigurationSetName=name, Enabled=False)
    full = ses.describe_configuration_set(ConfigurationSetName=name, ConfigurationSetAttributeNames=[
        "eventDestinations", "reputationOptions"])
    assert full["EventDestinations"][0]["MatchingEventTypes"] == ["send", "bounce"]
    assert full["EventDestinations"][0]["Enabled"] is False
    assert full["ReputationOptions"]["SendingEnabled"] is False
    ses.delete_configuration_set_event_destination(ConfigurationSetName=name, EventDestinationName="d")
    assert {"Name": name} in ses.list_configuration_sets()["ConfigurationSets"]
    ses.delete_configuration_set(ConfigurationSetName=name)


def test_v2_settings_bulk_contacts_and_pools(mcle):
    ses = client(mcle, "sesv2")
    domain = f"{uuid.uuid4().hex[:8]}.example.com"
    ses.create_email_identity(EmailIdentity=domain)
    name = f"n{uuid.uuid4().hex[:8]}"
    ses.create_configuration_set(ConfigurationSetName=name)
    ses.put_email_identity_configuration_set_attributes(EmailIdentity=domain, ConfigurationSetName=name)
    ses.put_email_identity_dkim_attributes(EmailIdentity=domain, SigningEnabled=False)
    ses.put_email_identity_feedback_attributes(EmailIdentity=domain, EmailForwardingEnabled=False)
    ses.put_email_identity_mail_from_attributes(EmailIdentity=domain, MailFromDomain=f"m.{domain}",
                                                BehaviorOnMxFailure="REJECT_MESSAGE")
    got = ses.get_email_identity(EmailIdentity=domain)
    assert got["ConfigurationSetName"] == name and got["DkimAttributes"]["SigningEnabled"] is False
    assert got["FeedbackForwardingStatus"] is False
    assert got["MailFromAttributes"]["BehaviorOnMxFailure"] == "REJECT_MESSAGE"
    signing = ses.put_email_identity_dkim_signing_attributes(EmailIdentity=domain, SigningAttributesOrigin="AWS_SES")
    assert len(signing["DkimTokens"]) == 3

    template = {"TemplateContent": {"Subject": "Hi {{who}}", "Text": "x"}, "TemplateData": '{"who": "all"}'}
    sent = ses.send_bulk_email(
        FromEmailAddress=f"a@{domain}", ConfigurationSetName=name,
        DefaultContent={"Template": template},
        BulkEmailEntries=[{"Destination": {"ToAddresses": ["b@example.net"]}},
                          {"Destination": {"ToAddresses": ["nonsense"]}}])["BulkEmailEntryResults"]
    assert [r["Status"] for r in sent] == ["SUCCESS", "FAILED"]
    ses.put_configuration_set_sending_options(ConfigurationSetName=name, SendingEnabled=False)
    assert ses.get_configuration_set(ConfigurationSetName=name)["SendingOptions"]["SendingEnabled"] is False

    ses.create_contact_list(ContactListName=name, Topics=[
        {"TopicName": "news", "DisplayName": "News", "DefaultSubscriptionStatus": "OPT_IN"}])
    assert error(ses.create_contact_list, ContactListName="second") == "LimitExceededException"
    ses.update_contact_list(ContactListName=name, Description="d")
    assert ses.get_contact_list(ContactListName=name)["Description"] == "d"
    assert [x["ContactListName"] for x in ses.list_contact_lists()["ContactLists"]] == [name]
    ses.create_contact(ContactListName=name, EmailAddress="c@example.net")
    ses.update_contact(ContactListName=name, EmailAddress="c@example.net", UnsubscribeAll=True)
    assert ses.get_contact(ContactListName=name, EmailAddress="c@example.net")["UnsubscribeAll"] is True
    assert len(ses.list_contacts(ContactListName=name)["Contacts"]) == 1
    ses.delete_contact(ContactListName=name, EmailAddress="c@example.net")
    ses.delete_contact_list(ContactListName=name)

    ses.create_dedicated_ip_pool(PoolName=name)
    ses.put_dedicated_ip_pool_scaling_attributes(PoolName=name, ScalingMode="MANAGED")
    assert ses.get_dedicated_ip_pool(PoolName=name)["DedicatedIpPool"]["ScalingMode"] == "MANAGED"
    assert name in ses.list_dedicated_ip_pools()["DedicatedIpPools"]
    pool_arn = f"arn:aws:ses:us-east-1:000000000000:dedicated-ip-pool/{name}"
    ses.tag_resource(ResourceArn=pool_arn, Tags=[{"Key": "a", "Value": "1"}])
    assert ses.list_tags_for_resource(ResourceArn=pool_arn)["Tags"] == [{"Key": "a", "Value": "1"}]
    ses.delete_dedicated_ip_pool(PoolName=name)


def test_new_operations_are_authorized(url):
    nobody = client(url, "ses", **user(url, ["s3:ListAllMyBuckets"], ["*"]))
    assert error(nobody.list_receipt_rule_sets) == "AccessDenied"
    allowed = client(url, "ses", **user(url, ["ses:ListReceiptRuleSets"], ["*"]))
    assert "RuleSets" in allowed.list_receipt_rule_sets()
    other = client(url, "sesv2", **user(url, ["ses:ListContactLists"], ["*"]))
    assert other.list_contact_lists()["ContactLists"] == []
    assert error(other.list_dedicated_ip_pools) == "AccessDeniedException"
