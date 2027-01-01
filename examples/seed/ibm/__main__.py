import os


def main(params):
    return {"body": f"{os.environ['GREETING']}, {params['name']}"}
