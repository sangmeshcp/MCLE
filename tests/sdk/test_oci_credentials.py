# verifies(L2): oci/identity: UploadApiKey, ListApiKeys, DeleteApiKey, CreateAuthToken, ListAuthTokens, UpdateAuthToken, DeleteAuthToken
# verifies(L2): oci/identity: CreateCustomerSecretKey, ListCustomerSecretKeys, UpdateCustomerSecretKey, DeleteCustomerSecretKey
# verifies(L2): oci/identity: CreateSmtpCredential, ListSmtpCredentials, UpdateSmtpCredential, DeleteSmtpCredential
import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

from test_oci_iam import TENANCY
from test_oci_iam_compartments import Tenant, enforce

M = oci.identity.models


def error(fn, *a, **kw):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        fn(*a, **kw)
    return e.value.status, e.value.code


def test_credentials(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    idc = t.idc
    user = idc.create_user(M.CreateUserDetails(compartment_id=TENANCY, name="dev", description="d")).data.id

    pem = rsa.generate_private_key(public_exponent=65537, key_size=2048).public_key().public_bytes(
        serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo).decode()
    key = idc.upload_api_key(user, M.CreateApiKeyDetails(key=pem)).data
    assert len(key.fingerprint.split(":")) == 16 and key.key_id.endswith(key.fingerprint)
    assert error(idc.upload_api_key, user, M.CreateApiKeyDetails(key=pem))[0] == 409
    assert error(idc.upload_api_key, user, M.CreateApiKeyDetails(key="nonsense"))[0] == 400
    assert [k.fingerprint for k in idc.list_api_keys(user).data] == [key.fingerprint]
    idc.delete_api_key(user, key.fingerprint)
    assert idc.list_api_keys(user).data == []

    for create, listed, update, delete, details, change, secret in [
        (idc.create_auth_token, idc.list_auth_tokens, idc.update_auth_token, idc.delete_auth_token,
         M.CreateAuthTokenDetails, M.UpdateAuthTokenDetails, "token"),
        (idc.create_smtp_credential, idc.list_smtp_credentials, idc.update_smtp_credential,
         idc.delete_smtp_credential, M.CreateSmtpCredentialDetails, M.UpdateSmtpCredentialDetails, "password"),
    ]:
        made = create(details(description="one"), user).data
        assert getattr(made, secret)
        assert [(x.id, getattr(x, secret, None)) for x in listed(user).data] == [(made.id, None)]
        update(user, made.id, change(description="two"))
        assert listed(user).data[0].description == "two"
        create(details(description="second"), user)
        assert error(create, details(description="third"), user) == (400, "LimitExceeded")
        delete(user, made.id)
        assert len(listed(user).data) == 1

    made = idc.create_customer_secret_key(M.CreateCustomerSecretKeyDetails(display_name="s3"), user).data
    assert made.key and made.display_name == "s3"
    idc.update_customer_secret_key(user, made.id, M.UpdateCustomerSecretKeyDetails(display_name="s4"))
    assert [(x.id, x.display_name) for x in idc.list_customer_secret_keys(user).data] == [(made.id, "s4")]
    idc.delete_customer_secret_key(user, made.id)

    reader = t.principal("cred-reader", "Allow group {group} to read users in tenancy")
    manager = t.principal("cred-manager", "Allow group {group} to manage users in tenancy")
    as_user = lambda who: oci.identity.IdentityClient(who[0], signer=who[1], service_endpoint=mcle)
    details = M.CreateAuthTokenDetails(description="x")
    enforce(mcle)
    try:
        assert as_user(reader).list_auth_tokens(user).status == 200
        assert error(as_user(reader).create_customer_secret_key,
                     M.CreateCustomerSecretKeyDetails(display_name="n"), user)[0] == 404
        assert as_user(manager).create_auth_token(details, user).data.token
    finally:
        enforce(mcle, "audit")
