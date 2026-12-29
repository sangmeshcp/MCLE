# verifies(L2): ibm/globaltagging: attach_tag, list_tags
"""Clients change the parts of one resource at the same time; none of the changes may be lost."""
import uuid
from concurrent.futures import ThreadPoolExecutor

import pytest
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import GlobalTaggingV1

from conftest import start

N = 16
ROUNDS = 40


@pytest.fixture(scope="module")
def mcle():
    # An emulator of its own: what these tests leave behind would show in others' listings.
    yield from start()


def at_once(change, items):
    with ThreadPoolExecutor(N) as pool:
        return list(pool.map(change, items))


def test_tags_attached_to_one_resource_at_once(mcle):
    tags = GlobalTaggingV1(authenticator=IAMAuthenticator("any-api-key", url=mcle))
    tags.set_service_url(mcle)
    tags.set_default_headers({"Host": "tags.global-search-tagging.cloud.ibm.com"})
    for _ in range(ROUNDS):
        crn = f"crn:v1:bluemix:public:cloud-object-storage:global:a/acct:{uuid.uuid4()}::"
        names = [f"t{i}" for i in range(N)]
        at_once(lambda n: tags.attach_tag(resources=[{"resource_id": crn}], tag_names=[n]), names)
        got = tags.list_tags(attached_to=crn, limit=100).get_result()["items"]
        assert set(names) - {t["name"] for t in got} == set()
