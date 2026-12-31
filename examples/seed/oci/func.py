import os


def handler(event, context):
    return {"greeting": f"{os.environ['GREETING']}, {event['name']}"}
