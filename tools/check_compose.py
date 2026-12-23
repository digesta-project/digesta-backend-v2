"""Verify the Compose stack's boundaries and the gateway without application secrets."""

import json
import os
from pathlib import Path
import subprocess
import sys
import time


TOOLS = Path(__file__).resolve().parent
IMAGE = "nginx:1.28.3-alpine"


def run(*args, check=True, env=None):
    return subprocess.run(
        list(args), check=check, text=True,
        capture_output=True, timeout=60, env=env,
    )


def verify_compose():
    # Only harmless synthetic paths are rendered, not the caller's secret setup.
    env = dict(os.environ, LOCAL_UID="1000", LOCAL_GID="1000",
               DIGESTA_LOCAL_DIR="/tmp/digesta-config-check-not-created",
               KREIVO_SNAPSHOT="/tmp/digesta-config-check-not-created.snap",
               ALLOWED_ORIGINS="http://localhost:3000")
    env.pop("PUBLIC_BASE_URL", None)
    args = ["docker", "compose", "-f", str(TOOLS / "compose.yaml")]
    config = json.loads(run(*args, "config", "--format", "json", env=env).stdout)
    services = config["services"]
    assert config["name"] == "digesta-kreivo-local"
    assert set(services) == {"api", "gateway", "postgres"}
    assert {name for name, svc in services.items() if svc.get("ports")} == {"gateway"}
    assert services["gateway"]["ports"][0]["host_ip"] == "127.0.0.1"
    assert services["gateway"]["ports"][0]["published"] == "8088"
    assert set(services["gateway"]["networks"]) == {"edge"}
    assert set(services["api"]["networks"]) == {"edge", "backend"}
    assert config["networks"]["backend"]["internal"] is True
    postgres = services["postgres"]
    assert set(postgres["networks"]) == {"backend"}
    assert postgres["environment"]["POSTGRES_USER"] == "digesta"
    assert postgres["environment"]["POSTGRES_DB"] == "digesta_adapter"
    assert postgres["volumes"][0]["source"] == "adapter-postgres-data"
    assert services["api"]["image"].startswith("digesta-")
    for name, service in services.items():
        for volume in service.get("volumes", []):
            assert "docker.sock" not in volume["source"], name
        # The PostgreSQL image manages its own user and writable data directory.
        if name == "postgres":
            continue
        assert service["user"].split(":")[0] != "0", name
        assert service["read_only"] is True, name
        assert service["cap_drop"] == ["ALL"], name
        assert "no-new-privileges:true" in service["security_opt"], name
        assert len(service["tmpfs"]) == 1 and "size=" in service["tmpfs"][0], name
    assert not services["gateway"].get("secrets")
    api = services["api"]
    assert {s["source"] for s in api["secrets"]} == {"derivation-secret", "bootstrap-admin-password"}
    assert api["environment"]["KREIVO_URL"] == "fork:/run/kreivo/kreivo.snap"
    # The checkout page is behind the gateway, and the API refuses to start
    # unless its origin is allowed.
    assert api["environment"]["PUBLIC_BASE_URL"] == "http://localhost:8088"
    assert api["environment"]["ALLOWED_ORIGINS"].split(",") == ["http://localhost:3000", "http://localhost:8088"]
    mounts = {volume["target"]: volume for volume in api["volumes"]}
    assert set(mounts) == {"/data", "/run/kreivo/kreivo.snap"}
    assert mounts["/run/kreivo/kreivo.snap"]["read_only"] is True
    assert not mounts["/data"].get("read_only")
    print("Compose isolation: PASS")


def verify_nginx():
    network = f"digesta-compose-check-{os.getpid()}"
    containers = []
    run("docker", "network", "create", "--internal", network)
    try:
        for label, config, alias in [
            ("adapter", "test-upstream.conf", "api"),
            ("gateway", "gateway.conf", "gateway"),
        ]:
            name = f"{network}-{label}"
            args = [
                "docker", "run", "--detach", "--name", name,
                "--network", network, "--network-alias", alias,
                "--user", "101:101", "--read-only", "--cap-drop", "ALL",
                "--security-opt", "no-new-privileges:true",
                "--tmpfs", "/tmp:rw,noexec,nosuid,size=32m",
                "--mount", f"type=bind,src={TOOLS / 'nginx' / config},dst=/etc/nginx/nginx.conf,readonly",
            ]
            result = run(*args, "--entrypoint", "nginx", IMAGE, "-g", "daemon off;", check=False)
            # Docker may create a container even when its startup subsequently fails.
            if result.returncode != 0:
                existing = run("docker", "container", "inspect", name, check=False)
                if existing.returncode == 0:
                    containers.append(name)
                raise RuntimeError(result.stderr)
            containers.append(name)
            run("docker", "exec", name, "nginx", "-t")
        gateway = containers[-1]

        def get(path, *headers):
            args = ["docker", "exec", gateway, "wget", "-S", "-O", "-", "-T", "3"]
            for header in headers:
                args += ["--header", header]
            return run(*args, f"http://127.0.0.1:8080{path}", check=False)

        for _ in range(40):
            response = get("/gateway-health")
            if response.returncode == 0:
                break
            time.sleep(0.25)
        assert response.returncode == 0 and response.stdout == "ok\n", response.stderr
        response = get("/")
        assert "404 Not Found" in response.stderr, response
        response = get("/api")
        assert "location: /api/" in response.stderr.lower(), response.stderr
        response = get("/api/probe?probe=preserved", "Origin: http://localhost:8088",
                       "X-CSRF-Token: probe-csrf", "Cookie: session=probe-cookie")
        assert response.stdout == "GET|/api/probe|preserved|http://localhost:8088|probe-csrf|session=probe-cookie", response
        response = get("/api/events", "Last-Event-ID: 42")
        assert response.returncode == 0 and "text/event-stream" in response.stderr
        assert response.stdout == "id: 42\nevent: probe\ndata: ok\n\n", response
        for path in ["/internal", "/internal/signing-jobs", "/api/internal/signing-jobs",
                     "/api/%69nternal/signing-jobs", "/health", "/ready", "/api/health"]:
            response = get(path)
            assert "404 Not Found" in response.stderr, (path, response)
        print("Nginx syntax, public routing, credential headers, SSE format/cursor, internal denial: PASS")
    finally:
        for name in reversed(containers):
            run("docker", "container", "rm", "--force", name)
        run("docker", "network", "rm", network)


if __name__ == "__main__":
    try:
        verify_compose()
        if "--config-only" not in sys.argv[1:]:
            verify_nginx()
    except subprocess.CalledProcessError as error:
        sys.exit(error.stderr or str(error))
