# verifies(L2): aws/iotwireless: CreateDestination, GetDestination, ListDestinations, UpdateDestination, DeleteDestination
# verifies(L2): aws/iotwireless: CreateDeviceProfile, GetDeviceProfile, ListDeviceProfiles, DeleteDeviceProfile
# verifies(L2): aws/iotwireless: CreateServiceProfile, GetServiceProfile, ListServiceProfiles, DeleteServiceProfile
# verifies(L2): aws/iotwireless: CreateWirelessDevice, GetWirelessDevice, ListWirelessDevices, UpdateWirelessDevice
# verifies(L2): aws/iotwireless: DeleteWirelessDevice, AssociateWirelessDeviceWithThing, DisassociateWirelessDeviceFromThing
# verifies(L2): aws/iotwireless: CreateWirelessGateway, GetWirelessGateway, ListWirelessGateways, UpdateWirelessGateway
# verifies(L2): aws/iotwireless: DeleteWirelessGateway, AssociateWirelessGatewayWithThing, DisassociateWirelessGatewayFromThing
# verifies(L2): aws/iotwireless: AssociateWirelessGatewayWithCertificate, GetWirelessGatewayCertificate
# verifies(L2): aws/iotwireless: DisassociateWirelessGatewayFromCertificate, TagResource, UntagResource, ListTagsForResource
"""IoT Wireless records over boto3."""
import json

import pytest
from botocore.exceptions import ClientError

from test_aws_iam_resources import client


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_devices_and_gateways(mcle):
    wireless, iot, iam = (client(mcle, n) for n in ("iotwireless", "iot", "iam"))
    trust = {"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "sts:AssumeRole",
             "Principal": {"Service": "iotwireless.amazonaws.com"}}]}
    role = iam.create_role(RoleName="radio", AssumeRolePolicyDocument=json.dumps(trust))["Role"]["Arn"]
    wireless.create_destination(Name="d", ExpressionType="RuleName", Expression="rule", RoleArn=role)
    wireless.update_destination(Name="d", Description="uplinks")
    assert wireless.get_destination(Name="d")["Description"] == "uplinks"
    assert len(wireless.list_destinations()["DestinationList"]) == 1
    profile = wireless.create_device_profile(Name="p", LoRaWAN={"MacVersion": "1.0.3"})["Id"]
    assert wireless.get_device_profile(Id=profile)["LoRaWAN"]["MacVersion"] == "1.0.3"
    service = wireless.create_service_profile(Name="s")["Id"]
    assert wireless.get_service_profile(Id=service)["Name"] == "s"
    assert len(wireless.list_device_profiles()["DeviceProfileList"]) == 1
    assert len(wireless.list_service_profiles()["ServiceProfileList"]) == 1

    assert code(wireless.create_wireless_device, Type="LoRaWAN", DestinationName="none",
                LoRaWAN={"DevEui": "0000000000000001"}) == "ResourceNotFoundException"
    device = wireless.create_wireless_device(
        Type="LoRaWAN", DestinationName="d", Tags=[{"Key": "a", "Value": "1"}],
        LoRaWAN={"DevEui": "0000000000000001", "DeviceProfileId": profile, "ServiceProfileId": service})
    wireless.update_wireless_device(Id=device["Id"], Name="sensor")
    got = wireless.get_wireless_device(Identifier="0000000000000001", IdentifierType="DevEui")
    assert got["Id"] == device["Id"] and got["Name"] == "sensor"
    assert len(wireless.list_wireless_devices(DestinationName="d")["WirelessDeviceList"]) == 1
    assert code(wireless.delete_device_profile, Id=profile) == "ConflictException"

    thing = iot.create_thing(thingName="t")["thingArn"]
    wireless.associate_wireless_device_with_thing(Id=device["Id"], ThingArn=thing)
    assert wireless.get_wireless_device(Identifier=device["Id"], IdentifierType="WirelessDeviceId")["ThingName"] == "t"
    wireless.disassociate_wireless_device_from_thing(Id=device["Id"])

    gateway = wireless.create_wireless_gateway(LoRaWAN={"GatewayEui": "a1b2c3d4e5f60718", "RfRegion": "US915"})["Id"]
    wireless.update_wireless_gateway(Id=gateway, Name="roof")
    assert wireless.get_wireless_gateway(Identifier=gateway, IdentifierType="WirelessGatewayId")["Name"] == "roof"
    assert len(wireless.list_wireless_gateways()["WirelessGatewayList"]) == 1
    wireless.associate_wireless_gateway_with_thing(Id=gateway, ThingArn=thing)
    wireless.disassociate_wireless_gateway_from_thing(Id=gateway)
    certificate = iot.create_keys_and_certificate(setAsActive=True)["certificateId"]
    assert code(wireless.associate_wireless_gateway_with_certificate, Id=gateway,
                IotCertificateId="0" * 64) == "ResourceNotFoundException"
    wireless.associate_wireless_gateway_with_certificate(Id=gateway, IotCertificateId=certificate)
    assert wireless.get_wireless_gateway_certificate(Id=gateway)["IotCertificateId"] == certificate
    wireless.disassociate_wireless_gateway_from_certificate(Id=gateway)
    assert code(wireless.get_wireless_gateway_certificate, Id=gateway) == "ResourceNotFoundException"

    arn = device["Arn"]
    wireless.tag_resource(ResourceArn=arn, Tags=[{"Key": "b", "Value": "2"}])
    wireless.untag_resource(ResourceArn=arn, TagKeys=["a"])
    assert wireless.list_tags_for_resource(ResourceArn=arn)["Tags"] == [{"Key": "b", "Value": "2"}]

    wireless.delete_wireless_device(Id=device["Id"])
    wireless.delete_wireless_gateway(Id=gateway)
    wireless.delete_device_profile(Id=profile)
    wireless.delete_service_profile(Id=service)
    wireless.delete_destination(Name="d")
