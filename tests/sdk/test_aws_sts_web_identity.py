# verifies(L2): aws/sts: GetWebIdentityToken, Jwks, OpenidConfiguration
# verifies(L2): aws/iam: EnableOutboundWebIdentityFederation, DisableOutboundWebIdentityFederation
# verifies(L2): aws/iam: GetOutboundWebIdentityFederationInfo
"""Outbound web identity federation: IAM turns it on, STS vends tokens a verifier can check."""
import base64
import json
import urllib.request

import pytest
from botocore.exceptions import ClientError

from test_aws_iam_resources import client


def part(token, i):
    text = token.split(".")[i]
    return json.loads(base64.urlsafe_b64decode(text + "=" * (-len(text) % 4)))


def fails(code, call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    assert e.value.response["Error"]["Code"] == code


def test_tokens_are_vended_and_verifiable(mcle):
    iam, sts = client(mcle, "iam"), client(mcle, "sts")
    fails("FeatureDisabled", iam.disable_outbound_web_identity_federation)
    ask = {"Audience": ["https://api.example.com"], "SigningAlgorithm": "RS256"}
    fails("OutboundWebIdentityFederationDisabledException", sts.get_web_identity_token, **ask)
    issuer = iam.enable_outbound_web_identity_federation()["IssuerIdentifier"]
    fails("FeatureEnabled", iam.enable_outbound_web_identity_federation)
    assert iam.get_outbound_web_identity_federation_info()["JwtVendingEnabled"] is True

    token = sts.get_web_identity_token(Tags=[{"Key": "team", "Value": "a"}], **ask)["WebIdentityToken"]
    claims = part(token, 1)
    assert claims["iss"] == issuer and claims["aud"] == "https://api.example.com"
    assert claims["sub"].startswith("arn:aws:") and claims["exp"] - claims["iat"] <= 301
    assert claims["https://sts.amazonaws.com/"]["request_tags"] == {"team": "a"}

    # A verifier sends no credentials.
    config = json.load(urllib.request.urlopen(issuer + "/.well-known/openid-configuration"))
    keys = json.load(urllib.request.urlopen(config["jwks_uri"]))["keys"]
    assert config["issuer"] == issuer and [k["kid"] for k in keys] == [part(token, 0)["kid"]]

    fails("ValidationError", sts.get_web_identity_token, Audience=["a"], SigningAlgorithm="ES384")
    iam.disable_outbound_web_identity_federation()
    fails("OutboundWebIdentityFederationDisabledException", sts.get_web_identity_token, **ask)
    assert iam.get_outbound_web_identity_federation_info()["JwtVendingEnabled"] is False


def test_reset_turns_the_feature_off(mcle):
    iam = client(mcle, "iam")
    sandbox = lambda request, **_: request.headers.add_header("x-mcle-sandbox", "federation-reset")
    iam.meta.events.register("before-sign.iam", sandbox)
    iam.enable_outbound_web_identity_federation()
    urllib.request.urlopen(urllib.request.Request(f"{mcle}/_mcle/reset", method="POST",
                                                  headers={"x-mcle-sandbox": "federation-reset"}))
    fails("FeatureDisabled", iam.disable_outbound_web_identity_federation)
