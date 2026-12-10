import json


def load_config(text: str):
    try:
        return json.loads(text)
    except Exception:
        pass
    return {}
