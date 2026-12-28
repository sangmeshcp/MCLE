# verifies(L2): azure/openai: Completions_Create, ImageGenerations_Create, Transcriptions_Create, Translations_Create
import io

import openai
import pytest

from conftest import start


@pytest.fixture(scope="module")
def client():
    for url in start():
        yield openai.AzureOpenAI(azure_endpoint=url, api_version="2024-10-21", api_key="k",
                                 max_retries=0, timeout=10)


def test_completions(client):
    got = client.completions.create(model="gpt-35-turbo-instruct", prompt="hello", echo=True)
    assert got.object == "text_completion" and got.choices[0].text.startswith("hellostub:")
    assert got.usage.total_tokens > 0
    chunks = list(client.completions.create(model="gpt-35-turbo-instruct", prompt="hello", stream=True))
    assert "".join(c.choices[0].text for c in chunks).startswith("stub:")
    with pytest.raises(openai.BadRequestError):
        client.completions.create(model="gpt-35-turbo-instruct", prompt="hello", best_of=2)


def test_placeholder_image(client):
    got = client.images.generate(model="dall-e-3", prompt="a cat", response_format="b64_json")
    assert got.data[0].b64_json.startswith("iVBOR")
    assert len(client.images.generate(model="dall-e-2", prompt="a cat", n=2).data) == 2


def test_stub_transcription_and_translation(client):
    audio = ("a.wav", io.BytesIO(b"RIFF\r\n\x00audio"), "audio/wav")
    for operation in (client.audio.transcriptions, client.audio.translations):
        audio[1].seek(0)
        assert "12 bytes" in operation.create(model="whisper", file=audio).text
    audio[1].seek(0)
    assert client.audio.transcriptions.create(model="whisper", file=audio, response_format="text").startswith("stub:")
