# verifies(L2): aws/account: PutAlternateContact, GetAlternateContact, DeleteAlternateContact
# verifies(L2): aws/account: PutContactInformation, GetContactInformation, ListRegions, GetRegionOptStatus
import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError


def client(sandbox):
    url, sb = sandbox
    return boto3.client("account", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x",
                        config=Config(retries={"max_attempts": 1}))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_contacts_and_regions(sandbox):
    a = client(sandbox)
    assert code(a.get_alternate_contact, AlternateContactType="BILLING") == "ResourceNotFoundException"
    contact = {"Name": "n", "Title": "t", "EmailAddress": "a@example.com", "PhoneNumber": "+1 555 0100"}
    a.put_alternate_contact(AlternateContactType="BILLING", **contact)
    assert a.get_alternate_contact(AlternateContactType="BILLING")["AlternateContact"]["Name"] == "n"
    assert code(a.put_alternate_contact, AlternateContactType="BILLING",
                **dict(contact, EmailAddress="nope")) == "ValidationException"
    assert code(a.get_alternate_contact, AlternateContactType="BILLING",
                AccountId="111111111111") == "AccessDeniedException"
    a.delete_alternate_contact(AlternateContactType="BILLING")
    assert code(a.delete_alternate_contact, AlternateContactType="BILLING") == "ResourceNotFoundException"
    info = {"FullName": "n", "AddressLine1": "1 Street", "City": "c", "PostalCode": "1",
            "CountryCode": "US", "PhoneNumber": "+1 555 0100"}
    a.put_contact_information(ContactInformation=info)
    assert a.get_contact_information()["ContactInformation"] == info

    first = a.list_regions(MaxResults=20)
    rest = a.list_regions(NextToken=first["NextToken"])
    assert len(first["Regions"]) + len(rest["Regions"]) == 34
    assert a.get_region_opt_status(RegionName="us-east-1")["RegionOptStatus"] == "ENABLED_BY_DEFAULT"
    disabled = a.list_regions(RegionOptStatusContains=["DISABLED"])["Regions"]
    assert {"RegionName": "af-south-1", "RegionOptStatus": "DISABLED"} in disabled
    assert code(a.get_region_opt_status, RegionName="nowhere-1") == "ValidationException"
