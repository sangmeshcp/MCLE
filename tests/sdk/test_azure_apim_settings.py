# verifies(L2): azure/apimanagement: SignInSettings_Get, SignInSettings_GetEntityTag, SignInSettings_Update, SignInSettings_CreateOrUpdate
# verifies(L2): azure/apimanagement: SignUpSettings_Get, SignUpSettings_GetEntityTag, SignUpSettings_Update, SignUpSettings_CreateOrUpdate
# verifies(L2): azure/apimanagement: DelegationSettings_Get, DelegationSettings_GetEntityTag, DelegationSettings_Update, DelegationSettings_CreateOrUpdate, DelegationSettings_ListSecrets
import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.apimanagement import ApiManagementClient
from azure.mgmt.apimanagement.models import (
    ApiManagementServiceResource,
    ApiManagementServiceSkuProperties,
    PortalDelegationSettings,
    PortalSigninSettings,
    PortalSignupSettings,
    RegistrationDelegationSettingsProperties,
    SubscriptionsDelegationSettingsProperties,
    TermsOfServiceProperties,
)
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-apim-settings"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def apim(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(
        RG, {"location": "eastus"}
    )
    client = ApiManagementClient(_UnusedCredential(), SUB, **kw)
    client.api_management_service.begin_create_or_update(
        RG,
        "svc-settings",
        ApiManagementServiceResource(
            location="eastus",
            sku=ApiManagementServiceSkuProperties(name="Developer", capacity=1),
            publisher_email="ops@example.com",
            publisher_name="ops",
        ),
    ).result()
    return client


def test_signin_settings(apim):
    s = apim.sign_in_settings
    assert s.get(RG, "svc-settings").enabled is False
    etag0 = s.get_entity_tag(RG, "svc-settings")
    assert etag0 is True

    created = s.create_or_update(RG, "svc-settings", PortalSigninSettings(enabled=True))
    assert created.enabled is True
    assert s.get(RG, "svc-settings").enabled is True

    s.update(RG, "svc-settings", "*", PortalSigninSettings(enabled=False))
    assert s.get(RG, "svc-settings").enabled is False

    etag = s.get(RG, "svc-settings", cls=lambda _r, _d, h: h)["ETag"]
    with pytest.raises(HttpResponseError) as bad:
        s.update(RG, "svc-settings", '"stale"', PortalSigninSettings(enabled=True))
    assert bad.value.status_code == 412
    assert s.get(RG, "svc-settings").enabled is False
    s.update(RG, "svc-settings", etag, PortalSigninSettings(enabled=True))
    assert s.get(RG, "svc-settings").enabled is True
    with pytest.raises(HttpResponseError) as stale:
        s.update(RG, "svc-settings", etag, PortalSigninSettings(enabled=False))
    assert stale.value.status_code == 412

    with pytest.raises(ResourceNotFoundError):
        s.get(RG, "missing-svc")
    with pytest.raises(ResourceNotFoundError):
        s.create_or_update(RG, "missing-svc", PortalSigninSettings(enabled=True))
    with pytest.raises(ResourceNotFoundError):
        s.update(RG, "missing-svc", "*", PortalSigninSettings(enabled=True))
    with pytest.raises(ResourceNotFoundError):
        s.get_entity_tag(RG, "missing-svc")


def test_signup_settings(apim):
    s = apim.sign_up_settings
    cur = s.get(RG, "svc-settings")
    assert cur.enabled is False and cur.terms_of_service.consent_required is False
    assert s.get_entity_tag(RG, "svc-settings") is True

    s.create_or_update(
        RG,
        "svc-settings",
        PortalSignupSettings(
            enabled=True,
            terms_of_service=TermsOfServiceProperties(text="be nice", enabled=True, consent_required=True),
        ),
    )
    got = s.get(RG, "svc-settings")
    assert got.enabled is True
    assert got.terms_of_service.text == "be nice" and got.terms_of_service.consent_required is True

    s.update(RG, "svc-settings", "*", PortalSignupSettings(enabled=False))
    got = s.get(RG, "svc-settings")
    assert got.enabled is False and got.terms_of_service.text == "be nice"

    with pytest.raises(ResourceNotFoundError):
        s.get(RG, "missing-svc")
    with pytest.raises(ResourceNotFoundError):
        s.update(RG, "missing-svc", "*", PortalSignupSettings(enabled=True))


def test_delegation_settings_and_secrets(apim):
    s = apim.delegation_settings
    cur = s.get(RG, "svc-settings")
    assert not cur.url and cur.subscriptions.enabled is False
    assert s.get_entity_tag(RG, "svc-settings") is True

    s.create_or_update(
        RG,
        "svc-settings",
        PortalDelegationSettings(
            url="https://example.com/delegate",
            subscriptions=SubscriptionsDelegationSettingsProperties(enabled=True),
            user_registration=RegistrationDelegationSettingsProperties(enabled=True),
            validation_key="dmFsaWRhdGlvbi1rZXktMTIzNDU2Nzg5MA==",
        ),
    )
    got = s.get(RG, "svc-settings")
    assert got.url == "https://example.com/delegate"
    assert got.subscriptions.enabled is True and got.user_registration.enabled is True
    assert not getattr(got, "validation_key", None)

    secrets = s.list_secrets(RG, "svc-settings")
    assert secrets.validation_key == "dmFsaWRhdGlvbi1rZXktMTIzNDU2Nzg5MA=="

    s.update(RG, "svc-settings", "*", PortalDelegationSettings(url="https://example.com/v2"))
    got = s.get(RG, "svc-settings")
    assert got.url == "https://example.com/v2" and got.subscriptions.enabled is True
    assert s.list_secrets(RG, "svc-settings").validation_key == secrets.validation_key

    with pytest.raises(ResourceNotFoundError):
        s.get(RG, "missing-svc")
    with pytest.raises(ResourceNotFoundError):
        s.list_secrets(RG, "missing-svc")
    with pytest.raises(ResourceNotFoundError):
        s.update(RG, "missing-svc", "*", PortalDelegationSettings(url="https://x"))
