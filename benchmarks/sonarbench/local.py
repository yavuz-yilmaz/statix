"""Disposable loopback-only SonarQube installation for an isolated experiment."""

import base64
import json
import os
import secrets
import subprocess
import time
import urllib.parse
import urllib.request
from contextlib import ExitStack, contextmanager

from .scans import PROFILE


def docker(*args, **env):
    return subprocess.check_output(["docker", *args], env={**os.environ, **env}, text=True).strip()


def initialize(host, project):
    # This is the initial setup of the new, empty container only.
    http = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    for _ in range(150):
        try:
            with http.open(host + "/api/system/status", timeout=3) as response:
                if json.load(response)["status"] == "UP":
                    break
        except OSError:
            pass
        time.sleep(2)
    else:
        raise TimeoutError("Disposable SonarQube did not start")

    def post(path, current, **parameters):
        auth = base64.b64encode(("admin:" + current).encode()).decode()
        req = urllib.request.Request(
            host + "/api/" + path,
            urllib.parse.urlencode(parameters).encode(),
            headers={"Authorization": "Basic " + auth},
        )
        with http.open(req, timeout=30) as response:
            return json.loads(response.read() or "{}")

    password = "Sq1!" + secrets.token_urlsafe(32)
    post("users/change_password", "admin", login="admin", previousPassword="admin", password=password)
    post("projects/create", password, project=project, name=project, visibility="private")
    for lang in ("py", "js"):
        post(
            "qualityprofiles/add_project", password, language=lang, qualityProfile=PROFILE, project=project
        )
    return post("user_tokens/generate", password, name="qualitybench-local")["token"]


@contextmanager
def isolated(project):
    """Use only cached images. Stop only the containers created by this invocation."""
    name = "statix-qb-" + secrets.token_hex(6)
    dbpass = secrets.token_urlsafe(36)
    with ExitStack() as cleanup:
        network = docker("network", "create", name)
        cleanup.callback(docker, "network", "rm", network)

        def start(*args, **env):
            container = docker("run", "--pull=never", "--rm", "-d", "--network", name, *args, **env)
            cleanup.callback(docker, "stop", container)
            return container

        start(
            "--name",
            name + "-db",
            "-e",
            "POSTGRES_PASSWORD",
            "-e",
            "POSTGRES_DB=sonar",
            "-e",
            "POSTGRES_USER=sonar",
            "postgres:17",
            POSTGRES_PASSWORD=dbpass,
        )
        server = start(
            "--ulimit",
            "nofile=131072:131072",
            "--ulimit",
            "nproc=8192:8192",
            "-p",
            "127.0.0.1::9000",
            "-e",
            f"SONAR_JDBC_URL=jdbc:postgresql://{name}-db:5432/sonar",
            "-e",
            "SONAR_JDBC_USERNAME=sonar",
            "-e",
            "SONAR_JDBC_PASSWORD",
            "-e",
            "SONAR_TELEMETRY_ENABLE=false",
            "sonarqube:community",
            SONAR_JDBC_PASSWORD=dbpass,
        )
        host = "http://" + docker("port", server, "9000/tcp")
        print("Starting disposable SonarQube on", host, flush=True)
        token = initialize(host, project)
        yield host, token
