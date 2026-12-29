# verifies(L2): oci/certificates: CreateCertificateAuthority, GetCertificateAuthority, ListCertificateAuthorities, UpdateCertificateAuthority
# verifies(L2): oci/certificates: ChangeCertificateAuthorityCompartment, ScheduleCertificateAuthorityDeletion, CancelCertificateAuthorityDeletion
# verifies(L2): oci/certificates: ListCertificateAuthorityVersions, GetCertificateAuthorityVersion, ScheduleCertificateAuthorityVersionDeletion
# verifies(L2): oci/certificates: CancelCertificateAuthorityVersionDeletion, RevokeCertificateAuthorityVersion
# verifies(L2): oci/certificates: CreateCertificate, GetCertificate, ListCertificates, UpdateCertificate, ChangeCertificateCompartment
# verifies(L2): oci/certificates: ScheduleCertificateDeletion, CancelCertificateDeletion, ListCertificateVersions, GetCertificateVersion
# verifies(L2): oci/certificates: ScheduleCertificateVersionDeletion, CancelCertificateVersionDeletion, RevokeCertificateVersion
# verifies(L2): oci/certificates: CreateCaBundle, ListCaBundles, GetCaBundle, UpdateCaBundle, DeleteCaBundle, ChangeCaBundleCompartment
# verifies(L2): oci/certificates: GetCertificateBundle, ListCertificateBundleVersions, GetCertificateAuthorityBundle, ListCertificateAuthorityBundleVersions
"""OCI Certificates with the OCI SDK; issued certificates are checked with `cryptography`."""
import datetime as dt
from concurrent.futures import ThreadPoolExecutor

import oci
import pytest
from conftest import start
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, padding, rsa
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID
from test_oci_iam import TENANCY
from test_oci_iam_compartments import Tenant, enforce

M = oci.certificates_management.models
NO_RETRY = oci.retry.NoneRetryStrategy()
COMP = "ocid1.compartment.oc1..certs"
VERSIONS = "ocid1.compartment.oc1..versions"
IMPORTS = "ocid1.compartment.oc1..imports"
MOVED = "ocid1.compartment.oc1..moved"
KMS = "ocid1.key.oc1..ca"


def clients(config, signer, url):
    kw = dict(signer=signer, service_endpoint=url, retry_strategy=NO_RETRY)
    return (oci.certificates_management.CertificatesManagementClient(config, **kw),
            oci.certificates.CertificatesClient(config, **kw))


def subject(name):
    return M.CertificateSubject(common_name=name, organization="Example", country="US")


def root_details(name, compartment=COMP, **kw):
    return M.CreateCertificateAuthorityDetails(
        name=name, compartment_id=compartment, kms_key_id=KMS,
        certificate_authority_config=M.CreateRootCaByGeneratingInternallyConfigDetails(
            version_name="v1", subject=subject(name), **kw))


def sub_details(name, issuer, compartment=COMP, **kw):
    return M.CreateCertificateAuthorityDetails(
        name=name, compartment_id=compartment, kms_key_id=KMS,
        certificate_authority_config=M.CreateSubordinateCaIssuedByInternalCaConfigDetails(
            issuer_certificate_authority_id=issuer, subject=subject(name), **kw))


def leaf_config(issuer, name, **kw):
    return M.CreateCertificateIssuedByInternalCaConfigDetails(
        issuer_certificate_authority_id=issuer, subject=subject(name),
        certificate_profile_type=kw.pop("profile", "TLS_SERVER"),
        subject_alternative_names=[M.CertificateSubjectAlternativeName(type="DNS", value=name),
                                   M.CertificateSubjectAlternativeName(type="IP", value="10.0.0.7")], **kw)


def leaf_details(name, config, compartment=COMP):
    return M.CreateCertificateDetails(name=name, compartment_id=compartment, certificate_config=config)


def refused(status, call):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        call()
    assert e.value.status == status, e.value
    return e.value


def pem(text):
    return x509.load_pem_x509_certificates(text.encode())


def signed_by(cert, issuer):
    key = issuer.public_key()
    if isinstance(key, rsa.RSAPublicKey):
        key.verify(cert.signature, cert.tbs_certificate_bytes, padding.PKCS1v15(), cert.signature_hash_algorithm)
    else:
        key.verify(cert.signature, cert.tbs_certificate_bytes, ec.ECDSA(cert.signature_hash_algorithm))
    assert cert.issuer == issuer.subject


def later(days):
    return dt.datetime.now(dt.timezone.utc) + dt.timedelta(days=days)


def test_issue_and_retrieve(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    mgmt, retrieval = clients(t.cfg, t.admin, mcle)
    root = mgmt.create_certificate_authority(root_details("root")).data
    assert (root.lifecycle_state, root.config_type, root.signing_algorithm) == (
        "ACTIVE", "ROOT_CA_GENERATED_INTERNALLY", "SHA256_WITH_RSA")
    assert root.current_version.version_number == 1 and "CURRENT" in root.current_version.stages
    sub = mgmt.create_certificate_authority(sub_details("sub", root.id, signing_algorithm="SHA384_WITH_ECDSA")).data
    made = mgmt.create_certificate(leaf_details("web", leaf_config(sub.id, "web.example.com",
                                                                   key_algorithm="ECDSA_P256"))).data
    assert (made.signature_algorithm, made.key_algorithm, made.issuer_certificate_authority_id) == (
        "SHA384_WITH_ECDSA", "ECDSA_P256", sub.id)
    assert made.subject.common_name == "web.example.com"

    bundle = retrieval.get_certificate_bundle(made.id).data
    assert bundle.certificate_bundle_type == "CERTIFICATE_CONTENT_PUBLIC_ONLY"
    assert not hasattr(bundle, "private_key_pem")
    leaf = pem(bundle.certificate_pem)[0]
    intermediate, top = pem(bundle.cert_chain_pem)
    signed_by(leaf, intermediate)
    signed_by(intermediate, top)
    signed_by(top, top)
    assert leaf.signature_hash_algorithm.name == "sha384"
    assert format(leaf.serial_number, "032x") == bundle.serial_number
    names = leaf.extensions.get_extension_for_class(x509.SubjectAlternativeName).value
    assert names.get_values_for_type(x509.DNSName) == ["web.example.com"]
    assert [str(a) for a in names.get_values_for_type(x509.IPAddress)] == ["10.0.0.7"]
    assert list(leaf.extensions.get_extension_for_class(x509.ExtendedKeyUsage).value) == [ExtendedKeyUsageOID.SERVER_AUTH]
    assert top.extensions.get_extension_for_class(x509.BasicConstraints).value.ca
    assert leaf.subject.get_attributes_for_oid(NameOID.ORGANIZATION_NAME)[0].value == "Example"

    with_key = retrieval.get_certificate_bundle(
        made.id, certificate_bundle_type="CERTIFICATE_CONTENT_WITH_PRIVATE_KEY").data
    key = serialization.load_pem_private_key(with_key.private_key_pem.encode(), None)
    assert key.public_key().public_numbers() == leaf.public_key().public_numbers()

    authority = retrieval.get_certificate_authority_bundle(sub.id).data
    assert authority.certificate_authority_name == "sub"
    assert pem(authority.certificate_pem) == [intermediate] and pem(authority.cert_chain_pem) == [top]
    assert not hasattr(authority, "private_key_pem")

    assert [c.name for c in mgmt.list_certificates(compartment_id=COMP).data.items] == ["web"]
    assert [c.name for c in mgmt.list_certificates(issuer_certificate_authority_id=sub.id).data.items] == ["web"]
    assert {c.name for c in mgmt.list_certificate_authorities(compartment_id=COMP).data.items} == {"root", "sub"}
    assert [c.id for c in mgmt.list_certificate_authorities(certificate_authority_id=root.id).data.items] == [root.id]

    refused(409, lambda: mgmt.create_certificate(leaf_details("web", leaf_config(sub.id, "web.example.com"))))
    refused(400, lambda: mgmt.create_certificate(leaf_details("late", leaf_config(
        sub.id, "late.example.com", validity=M.Validity(time_of_validity_not_after=later(20000))))))
    refused(404, lambda: mgmt.create_certificate(leaf_details("lost", leaf_config(
        "ocid1.certificateauthority.oc1..none", "lost.example.com"))))
    refused(400, lambda: mgmt.create_certificate_authority(root_details("sha512", signing_algorithm="SHA512_WITH_ECDSA")))


def test_versions_and_deletion(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    mgmt, retrieval = clients(t.cfg, t.admin, mcle)
    root = mgmt.create_certificate_authority(root_details("rotating", VERSIONS, signing_algorithm="SHA256_WITH_ECDSA")).data
    cert = mgmt.create_certificate(leaf_details("api", leaf_config(root.id, "api.example.com",
                                                                   version_name="one"), VERSIONS)).data

    def renew(name, stage):
        config = M.UpdateCertificateIssuedByInternalCaConfigDetails(version_name=name, stage=stage)
        return mgmt.update_certificate(cert.id, M.UpdateCertificateDetails(certificate_config=config)).data

    assert renew("two", "PENDING").current_version.version_number == 1
    listed = {v.version_number: v.stages for v in mgmt.list_certificate_versions(cert.id).data.items}
    assert listed == {1: ["CURRENT"], 2: ["PENDING", "LATEST"]}
    assert retrieval.get_certificate_bundle(cert.id, stage="PENDING").data.version_number == 2
    assert retrieval.get_certificate_bundle(cert.id).data.version_number == 1
    promoted = mgmt.update_certificate(cert.id, M.UpdateCertificateDetails(current_version_number=2)).data
    assert promoted.current_version.version_number == 2
    assert mgmt.get_certificate_version(cert.id, 1).data.stages == ["PREVIOUS"]
    assert retrieval.get_certificate_bundle(cert.id, version_number=1).data.version_name == "one"
    assert retrieval.get_certificate_bundle(cert.id, certificate_version_name="two").data.version_number == 2
    assert [v.version_number for v in retrieval.list_certificate_bundle_versions(cert.id).data.items] == [1, 2]

    # Versions added at once are all kept, with distinct numbers.
    with ThreadPoolExecutor(6) as pool:
        list(pool.map(lambda i: renew(f"p{i}", "PENDING"), range(6)))
    assert [v.version_number for v in mgmt.list_certificate_versions(cert.id).data.items] == list(range(1, 9))

    refused(409, lambda: mgmt.schedule_certificate_version_deletion(
        cert.id, 2, M.ScheduleCertificateVersionDeletionDetails()))
    mgmt.schedule_certificate_version_deletion(cert.id, 1, M.ScheduleCertificateVersionDeletionDetails())
    assert mgmt.get_certificate_version(cert.id, 1).data.time_of_deletion
    mgmt.cancel_certificate_version_deletion(cert.id, 1)
    assert mgmt.get_certificate_version(cert.id, 1).data.time_of_deletion is None
    mgmt.revoke_certificate_version(cert.id, 1, M.RevokeCertificateVersionDetails(revocation_reason="SUPERSEDED"))
    assert mgmt.get_certificate_version(cert.id, 1).data.revocation_status.revocation_reason == "SUPERSEDED"
    refused(409, lambda: mgmt.update_certificate(cert.id, M.UpdateCertificateDetails(current_version_number=1)))

    again = M.UpdateRootCaByGeneratingInternallyConfigDetails(version_name="second", stage="CURRENT")
    rotated = mgmt.update_certificate_authority(
        root.id, M.UpdateCertificateAuthorityDetails(certificate_authority_config=again)).data
    assert rotated.current_version.version_number == 2
    assert [v.version_number for v in mgmt.list_certificate_authority_versions(root.id).data.items] == [1, 2]
    assert [v.version_number for v in retrieval.list_certificate_authority_bundle_versions(root.id).data.items] == [1, 2]
    mgmt.schedule_certificate_authority_version_deletion(
        root.id, 1, M.ScheduleCertificateAuthorityVersionDeletionDetails(time_of_deletion=later(3)))
    mgmt.cancel_certificate_authority_version_deletion(root.id, 1)
    mgmt.revoke_certificate_authority_version(
        root.id, 1, M.RevokeCertificateAuthorityVersionDetails(revocation_reason="KEY_COMPROMISE"))
    assert mgmt.get_certificate_authority_version(root.id, 1).data.revocation_status

    def schedule_root(days):
        mgmt.schedule_certificate_authority_deletion(
            root.id, M.ScheduleCertificateAuthorityDeletionDetails(time_of_deletion=later(days)))

    refused(409, lambda: schedule_root(10))
    refused(400, lambda: mgmt.schedule_certificate_deletion(
        cert.id, M.ScheduleCertificateDeletionDetails(time_of_deletion=later(-1))))
    mgmt.schedule_certificate_deletion(cert.id, M.ScheduleCertificateDeletionDetails(time_of_deletion=later(10)))
    assert mgmt.get_certificate(cert.id).data.lifecycle_state == "PENDING_DELETION"
    refused(404, lambda: retrieval.get_certificate_bundle(cert.id))
    refused(409, lambda: renew("no", "CURRENT"))
    mgmt.cancel_certificate_deletion(cert.id)
    assert mgmt.get_certificate(cert.id).data.lifecycle_state == "ACTIVE"
    mgmt.schedule_certificate_deletion(cert.id, M.ScheduleCertificateDeletionDetails(time_of_deletion=later(10)))
    schedule_root(10)
    refused(409, lambda: mgmt.create_certificate(leaf_details("no", leaf_config(root.id, "no.example.com"))))
    mgmt.cancel_certificate_authority_deletion(root.id)

    mgmt.change_certificate_compartment(cert.id, M.ChangeCertificateCompartmentDetails(compartment_id=MOVED))
    mgmt.change_certificate_authority_compartment(
        root.id, M.ChangeCertificateAuthorityCompartmentDetails(compartment_id=MOVED))
    assert [c.id for c in mgmt.list_certificates(compartment_id=MOVED).data.items] == [cert.id]
    assert mgmt.get_certificate_authority(root.id).data.compartment_id == MOVED


def test_import_and_ca_bundles(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    mgmt, retrieval = clients(t.cfg, t.admin, mcle)
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "imported.example.com")])
    now = dt.datetime.now(dt.timezone.utc).replace(microsecond=0)
    made = (x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(key.public_key())
            .serial_number(4660).not_valid_before(now).not_valid_after(now + dt.timedelta(days=30))
            .add_extension(x509.SubjectAlternativeName([x509.DNSName("imported.example.com")]), False)
            .sign(key, hashes.SHA256()))
    cert_pem = made.public_bytes(serialization.Encoding.PEM).decode()

    def key_pem(k):
        return k.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                               serialization.NoEncryption()).decode()

    def imported(private, cert_name="ext"):
        return leaf_details(cert_name, M.CreateCertificateByImportingConfigDetails(
            certificate_pem=cert_pem, cert_chain_pem=cert_pem, private_key_pem=private), IMPORTS)

    other = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    refused(400, lambda: mgmt.create_certificate(imported(key_pem(other))))
    got = mgmt.create_certificate(imported(key_pem(key))).data
    assert (got.config_type, got.key_algorithm, got.signature_algorithm) == ("IMPORTED", "RSA2048", "SHA256_WITH_RSA")
    assert got.subject.common_name == "imported.example.com"
    assert got.current_version.serial_number == "1234"
    assert got.current_version.validity.time_of_validity_not_after == now + dt.timedelta(days=30)
    assert got.current_version.subject_alternative_names[0].value == "imported.example.com"
    assert pem(retrieval.get_certificate_bundle(got.id).data.certificate_pem) == [made]

    refused(400, lambda: mgmt.create_ca_bundle(
        M.CreateCaBundleDetails(name="bad", compartment_id=IMPORTS, ca_bundle_pem="not a certificate")))
    bundle = mgmt.create_ca_bundle(
        M.CreateCaBundleDetails(name="trust", compartment_id=IMPORTS, ca_bundle_pem=cert_pem)).data
    assert bundle.lifecycle_state == "ACTIVE"
    assert [b.name for b in mgmt.list_ca_bundles(compartment_id=IMPORTS).data.items] == ["trust"]
    assert retrieval.get_ca_bundle(bundle.id).data.ca_bundle_pem == cert_pem
    mgmt.update_ca_bundle(bundle.id, M.UpdateCaBundleDetails(description="roots", ca_bundle_pem=cert_pem * 2))
    assert mgmt.get_ca_bundle(bundle.id).data.description == "roots"
    assert len(pem(retrieval.get_ca_bundle(bundle.id).data.ca_bundle_pem)) == 2
    mgmt.change_ca_bundle_compartment(bundle.id, M.ChangeCaBundleCompartmentDetails(compartment_id=MOVED))
    assert mgmt.get_ca_bundle(bundle.id).data.compartment_id == MOVED
    mgmt.delete_ca_bundle(bundle.id)
    assert mgmt.get_ca_bundle(bundle.id).data.lifecycle_state == "DELETED"
    assert mgmt.list_ca_bundles(compartment_id=MOVED).data.items == []


def test_certificate_permissions_under_enforce(tmp_path):
    for url in start():
        tenant = Tenant(url, tmp_path)
        allowed = tenant.compartment(TENANCY, "certs")
        sibling = tenant.compartment(TENANCY, "other")

        def principal(name, *statements):
            config, signer = tenant.principal(name, *statements)
            return clients(config, signer, url)

        grant = "Allow group {group} to %s in compartment id " + allowed
        owners, _ = principal("owners", grant % "manage certificate-authority-family")
        issuers, _ = principal("issuers", grant % "manage leaf-certificate-family")
        _, readers = principal("readers", grant % "read leaf-certificate-bundles")
        enforce(url)
        root = owners.create_certificate_authority(root_details("root", allowed)).data

        def issue(client, name, compartment=allowed):
            return client.create_certificate(
                leaf_details(name, leaf_config(root.id, f"{name}.example.com"), compartment)).data

        cert = issue(owners, "a")
        assert readers.get_certificate_bundle(cert.id).data.certificate_pem
        # Issuing from an authority takes a permission on the authority, not only on certificates.
        for call in (lambda: issue(issuers, "b"),
                     lambda: issue(owners, "c", sibling),
                     lambda: issuers.get_certificate_authority(root.id),
                     lambda: readers.get_certificate_authority_bundle(root.id),
                     lambda: owners.create_certificate_authority(root_details("x", sibling))):
            assert refused(404, call).code == "NotAuthorizedOrNotFound"
        assert issuers.get_certificate(cert.id).data.id == cert.id
