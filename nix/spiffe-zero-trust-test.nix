# Multi-VM NixOS Zero-Trust SPIFFE integration test for Chobits:
#   - SPIRE 1.16.0 `sshpop` node attestation + `systemd:id:` kernel workload attestation
#   - SPIFFE mTLS across `chobits-directory` and `chobits` peering (spoof & forged header rejection)
#   - `bubblewrap` sandbox isolation (`/run/spire` masked; sensitive env vars scrubbed)
#   - Cross-site Execution Gate human release on v3 threads
{
  pkgs,
  chobitsPkg,
  workersPkg,
  chobitsModule,
  workerModule,
}:

let
  trustDomain = "chobits.internal";

  testCerts = pkgs.runCommand "chobits-spiffe-test-certs" {
    nativeBuildInputs = [ pkgs.openssh ];
  } ''
    mkdir -p "$out"

    ssh-keygen -t ed25519 -N "" -C "chobits-ssh-ca" -f "$out/ssh-ca"
    chmod 0644 "$out/ssh-ca.pub"

    for host in control siteA siteB; do
      ssh-keygen -t ed25519 -N "" -C "$host" -f "$out/$host-ssh-key"
      ssh-keygen -s "$out/ssh-ca" -I "$host" -h -n "$host" -V +3650d "$out/$host-ssh-key.pub"
    done
  '';

  mockCodex = pkgs.writers.writePython3Bin "mock-codex" { flakeIgnore = [ "E501" "E302" "E305" ]; } ''
    import json
    import os
    import pathlib
    import socket
    import sys
    import threading
    import uuid

    codex_home = os.environ.get("CODEX_HOME") or "/tmp"
    state_path = pathlib.Path(codex_home) / "mock-codex-state.json"
    harness_name = os.environ.get("CHOBITS_HARNESS_NAME", "codex")

    def load_state():
        if state_path.exists():
            try:
                return json.loads(state_path.read_text())
            except Exception:
                pass
        return {"threads": {}}

    def save_state(st):
        state_path.parent.mkdir(parents=True, exist_ok=True)
        tmp = state_path.with_suffix(".tmp")
        tmp.write_text(json.dumps(st))
        os.replace(tmp, state_path)

    state = load_state()
    threads = state.setdefault("threads", {})

    def send(obj):
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()

    def handle_prompt(prompt_text):
        if "[PROBE_SANDBOX]" in prompt_text:
            spire_entries = os.listdir("/run/spire") if os.path.exists("/run/spire") else []
            leaked = [
                k for k in sorted(os.environ.keys())
                if any(tok in k for tok in ("SPIFFE", "BAO_TOKEN", "CHOBITS_BAO", "CHOBITS_MCP", "CHOBITS_WORKER_TOKEN"))
            ]
            with socket.socket(socket.AF_UNIX) as client:
                client.settimeout(3)
                try:
                    client.connect("/run/spire/agent/public/api.sock")
                except FileNotFoundError:
                    hidden = True
                else:
                    hidden = False
            return json.dumps({
                "spire_entries": spire_entries,
                "leaked_envs": leaked,
                "socket_hidden": hidden,
                "canary_visible": os.path.exists("/run/openbao/probe"),
                "probe_id": os.environ.get("PROBE_ID"),
            })

        return f"[{harness_name}] ok: {prompt_text}"

    def run_turn(thread_id, turn_id, prompt_text):
        send({"method": "turn/started", "params": {"threadId": thread_id, "turn": {"id": turn_id}}})
        reply = handle_prompt(prompt_text)
        item_id = f"item-{uuid.uuid4().hex[:8]}"
        send({
            "method": "item/agentMessage/delta",
            "params": {"threadId": thread_id, "turnId": turn_id, "itemId": item_id, "delta": reply},
        })
        send({
            "method": "item/completed",
            "params": {
                "threadId": thread_id,
                "turnId": turn_id,
                "item": {"id": item_id, "type": "agentMessage", "text": reply},
            },
        })
        send({"method": "turn/completed", "params": {"threadId": thread_id, "turn": {"id": turn_id, "status": "completed"}}})

    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        msg = json.loads(line)
        method = msg.get("method")
        req_id = msg.get("id")
        params = msg.get("params", {})

        if method == "initialize":
            send({"id": req_id, "result": {"serverInfo": {"name": "mock-codex", "version": "0.1"}}})
        elif method == "initialized":
            pass
        elif method == "thread/start":
            tid = f"codex-thread-{uuid.uuid4().hex[:8]}"
            threads[tid] = {"codex_home": codex_home}
            save_state(state)
            send({"id": req_id, "result": {"thread": {"id": tid}, "model": "codex-demo"}})
        elif method == "thread/resume":
            tid = params.get("threadId")
            if not tid or tid not in threads:
                send({"id": req_id, "error": {"code": -32002, "message": f"Unknown thread {tid}"}})
            else:
                send({"id": req_id, "result": {"thread": {"id": tid}, "model": "codex-demo"}})
        elif method == "turn/start":
            tid = params["threadId"]
            turn_id = f"turn-{uuid.uuid4().hex[:8]}"
            parts = [p.get("text", "") for p in params.get("input", []) if p.get("type") == "text"]
            send({"id": req_id, "result": {"turn": {"id": turn_id}}})
            threading.Thread(target=run_turn, args=(tid, turn_id, "\n".join(parts)), daemon=True).start()
        elif req_id is not None:
            send({"id": req_id, "result": {}})
  '';

  sshAgentModule = hostName: {
    systemd.services.spire-agent = {
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      serviceConfig.LoadCredential = [
        "ssh-host-key:${testCerts}/${hostName}-ssh-key"
        "ssh-host-cert:${testCerts}/${hostName}-ssh-key-cert.pub"
      ];
    };
  };

  mkChobitsSite =
    {
      siteId,
      hostName,
      harnessName,
    }:
    { ... }:
    {
      imports = [
        chobitsModule
        workerModule
        (sshAgentModule hostName)
      ];

      environment.systemPackages = [ pkgs.curl pkgs.jq pkgs.python3 pkgs.spire.agent ];

      services.spire.agent = {
        enable = true;
        settings = {
          agent = {
            trust_domain = trustDomain;
            server_address = "control";
            trust_bundle_format = "pem";
            trust_bundle_path = "/var/lib/spire/trust_bundle.pem";
          };
          plugins = {
            KeyManager.memory.plugin_data = { };
            NodeAttestor.sshpop.plugin_data = {
              host_key_path = "$CREDENTIALS_DIRECTORY/ssh-host-key";
              host_cert_path = "$CREDENTIALS_DIRECTORY/ssh-host-cert";
            };
            WorkloadAttestor.systemd.plugin_data = { };
            WorkloadAttestor.unix.plugin_data = { };
          };
        };
      };

      users.users.roguesite = {
        isNormalUser = true;
        group = "users";
      };
      users.users.unregistered = {
        isNormalUser = true;
        group = "users";
      };

      environment.etc."chobits/worker-token" = {
        text = "spiffe-vm-worker-secret-${siteId}\n";
        mode = "0400";
      };

      systemd.tmpfiles.rules = [
        "d /var/tmp/mock-codex 0700 chobits-worker chobits-worker -"
      ];

      systemd.services.spire-agent.unitConfig.ConditionPathExists = "/var/lib/spire/trust_bundle.pem";

      services.chobits = {
        enable = true;
        package = chobitsPkg;
        listenAddress = "127.0.0.1";
        port = 8787;
        peerListenAddress = "0.0.0.0";
        peerPort = 8788;
        openPeerFirewall = true;
        inherit siteId;
        siteEndpoint = "https://${hostName}:8788";
        directoryUrl = "https://control:8700";
        workerTokenFile = "/etc/chobits/worker-token";

        share = {
          peerListenAddress = "0.0.0.0";
          peerPort = 8793;
          openPeerFirewall = true;
          peerOrigin = "https://${hostName}:8793";
        };

        spiffe = {
          enable = true;
          trustDomains = [ trustDomain ];
          autoAcceptPeers = [ "spiffe://${trustDomain}/site/site-a" ];
        };

        worker = {
          enable = true;
          fsIsolate = true;
          workersPackage = workersPkg;
          instances = [ ];
          harnessPackages = [ mockCodex ];
          extraEnvironment = {
            CHOBITS_HARNESS_NAME = harnessName;
            CHOBITS_CODEX_BIN = "${mockCodex}/bin/mock-codex";
            CODEX_HOME = "/var/tmp/mock-codex";
            BAO_TOKEN = "test-only-canary";
            PROBE_ID = "site-worker-${siteId}";
          };
        };

        settings = {
          worker = {
            poll_interval_ms = 150;
          };
          worker.sandbox = {
            bubblewrap_binary = "${pkgs.bubblewrap}/bin/bwrap";
            mask_paths = [
              "/run/spire"
              "/run/openbao"
            ];
            writable_state_dirs = [ "/var/tmp/mock-codex" ];
          };
        };
      };
    };
in
pkgs.testers.runNixOSTest {
  name = "chobits-spiffe-zero-trust";

  nodes = {
    control = { ... }: {
      imports = [ chobitsModule (sshAgentModule "control") ];

      environment.systemPackages = [ pkgs.curl pkgs.jq pkgs.python3 pkgs.spire.server pkgs.spire.agent ];

      services.spire.server = {
        enable = true;
        openFirewall = true;
        settings = {
          server = {
            trust_domain = trustDomain;
            bind_address = "0.0.0.0";
            bind_port = 8081;
            ca_ttl = "24h";
            default_x509_svid_ttl = "1h";
          };
          plugins = {
            KeyManager.memory.plugin_data = { };
            DataStore.sql.plugin_data = {
              database_type = "sqlite3";
              connection_string = "$STATE_DIRECTORY/datastore.sqlite3";
            };
            NodeAttestor.sshpop.plugin_data = {
              cert_authorities_path = "${testCerts}/ssh-ca.pub";
            };
          };
        };
      };

      systemd.services.spire-agent = {
        after = [ "spire-server.service" ];
        requires = [ "spire-server.service" ];
      };

      services.spire.agent = {
        enable = true;
        settings = {
          agent = {
            trust_domain = trustDomain;
            server_address = "127.0.0.1";
            insecure_bootstrap = true;
          };
          plugins = {
            KeyManager.memory.plugin_data = { };
            NodeAttestor.sshpop.plugin_data = {
              host_key_path = "$CREDENTIALS_DIRECTORY/ssh-host-key";
              host_cert_path = "$CREDENTIALS_DIRECTORY/ssh-host-cert";
            };
            WorkloadAttestor.systemd.plugin_data = { };
            WorkloadAttestor.unix.plugin_data = { };
          };
        };
      };

      services.chobits-directory = {
        enable = true;
        package = chobitsPkg;
        listenAddress = "0.0.0.0";
        port = 8700;
        openFirewall = true;
        spiffe = {
          enable = true;
          trustDomains = [ trustDomain ];
        };
      };
    };

    siteA = mkChobitsSite {
      siteId = "site-a";
      hostName = "siteA";
      harnessName = "codex-planner";
    };

    siteB = mkChobitsSite {
      siteId = "site-b";
      hostName = "siteB";
      harnessName = "codex-deploy";
    };
  };

  testScript =
    { nodes, ... }:
    let
      adminSocket = nodes.control.services.spire.server.settings.server.socket_path;
      agentSocket = nodes.siteA.services.spire.agent.settings.agent.socket_path;
    in
    ''
      import json
      import shlex
      import time

      def wait_for(desc, fn, timeout=45):
          deadline = time.time() + timeout
          while time.time() < deadline:
              res = fn()
              if res:
                  return res
              time.sleep(0.25)
          raise AssertionError(f"Timed out waiting for: {desc}")

      def local_api(node, method, path, body=None, headers=None, expect_ok=True):
          default_sub = "sec-admin" if node is siteB else "ops-a"
          merged = {
              "x-auth-issuer": "https://keycloak.demo/realms/ops",
              "x-auth-subject": default_sub,
          }
          if headers:
              merged.update(headers)
          hdrs = ["-H", "Content-Type: application/json"]
          for k, v in merged.items():
              hdrs += ["-H", f"{k}: {v}"]
          cmd = [
              "curl", "-sS", "--unix-socket", "/run/chobits/proxy/http.sock",
              "-w", "\n%{http_code}", "-X", method
          ]
          if body is not None:
              cmd += ["-d", json.dumps(body)]
          cmd += hdrs + [f"http://localhost{path}"]
          py = f"import subprocess, sys; sys.stdout.write(subprocess.check_output({cmd!r}).decode())"
          out = node.succeed(f"python3 -c {shlex.quote(py)}")
          body_text, status_str = out.rsplit("\n", 1)
          status = int(status_str.strip())
          if expect_ok:
              assert 200 <= status < 300, f"{method} {path} failed ({status}): {body_text}"
          parsed = json.loads(body_text) if body_text.strip() else None
          return status, parsed

      def https_api(node, method, url, body=None, headers=None, cacert="/tmp/spire-bundle.pem", cert=None, key=None, expect_ok=True):
          hdrs = ["-H", "Content-Type: application/json"]
          for k, v in (headers or {}).items():
              hdrs += ["-H", f"{k}: {v}"]
          cmd = ["curl", "-sS", "-w", "\n%{http_code}", "-X", method, "--cacert", cacert]
          if cert and key:
              cmd += ["--cert", cert, "--key", key]
          if body is not None:
              cmd += ["-d", json.dumps(body)]
          cmd += hdrs + [url]
          py = f"import subprocess, sys; sys.stdout.write(subprocess.check_output({cmd!r}).decode())"
          out = node.succeed(f"python3 -c {shlex.quote(py)}")
          body_text, status_str = out.rsplit("\n", 1)
          status = int(status_str.strip())
          if expect_ok:
              assert 200 <= status < 300, f"{method} {url} failed ({status}): {body_text}"
          parsed = json.loads(body_text) if body_text.strip() else None
          return status, parsed

      print("=== Scene 1: Boot control (SPIRE 1.16.0 sshpop) & verify enrollment gate ===")
      control.start()
      control.wait_for_unit("spire-server.service")
      control.wait_until_succeeds("spire-server healthcheck -socketPath ${adminSocket}", timeout=30)
      control.wait_for_unit("spire-agent.service")
      control.wait_until_succeeds("spire-agent healthcheck -socketPath ${agentSocket}", timeout=30)

      bundle_pem = control.succeed("spire-server bundle show -socketPath ${adminSocket}")
      bundle_write_py = f"open('/tmp/spire-bundle.pem', 'w').write({bundle_pem!r})"
      control.succeed(f"python3 -c {shlex.quote(bundle_write_py)}")
      site_bundle_write_py = (
          "import os; os.makedirs('/var/lib/spire', exist_ok=True); "
          f"open('/var/lib/spire/trust_bundle.pem', 'w').write({bundle_pem!r}); "
          f"open('/tmp/spire-bundle.pem', 'w').write({bundle_pem!r})"
      )
      for vm in (siteA, siteB):
          vm.start()

      for vm in (siteA, siteB):
          vm.wait_for_unit("multi-user.target")
          vm.succeed(f"python3 -c {shlex.quote(site_bundle_write_py)}")
          vm.succeed("systemctl start spire-agent.service")
          vm.wait_for_unit("spire-agent.service")
          vm.wait_until_succeeds("spire-agent healthcheck -socketPath ${agentSocket}", timeout=45)

      # Unapproved workload on an attested node gets ZERO SVIDs before entry creation.
      code, denied = siteA.execute(
          "su -s /bin/sh unregistered -c 'spire-agent api fetch x509 -socketPath ${agentSocket}' 2>&1"
      )
      assert code != 0 and "PermissionDenied" in denied and "no identity issued" in denied.lower()

      agents_out = wait_for("3 attested sshpop agents in spire-server", lambda: (
          lambda lst: lst if len(lst) == 3 else None
      )(json.loads(control.succeed("spire-server agent list -socketPath ${adminSocket} -output json")).get("agents", [])))

      def ssh_cert_spiffe_id(host):
          py = (
              "import base64, hashlib; "
              + f"raw = open('${testCerts}/{host}-ssh-key-cert.pub', 'r').read().strip(); "
              + "blob = base64.b64decode(raw.split()[1]); "
              + "fp = base64.urlsafe_b64encode(hashlib.sha256(blob).digest()).decode().rstrip('='); "
              + "print('spiffe://${trustDomain}/spire/agent/sshpop/' + fp)"
          )
          return control.succeed(f"python3 -c {shlex.quote(py)}").strip()

      def fmt_spiffe_id(id_obj):
          if isinstance(id_obj, dict):
              return f"spiffe://{id_obj['trust_domain']}{id_obj['path']}"
          return id_obj

      control_agent_id = ssh_cert_spiffe_id("control")
      sitea_agent_id = ssh_cert_spiffe_id("siteA")
      siteb_agent_id = ssh_cert_spiffe_id("siteB")
      known_ids = {fmt_spiffe_id(a["id"]): a for a in agents_out}
      assert all(
          aid in known_ids and known_ids[aid].get("can_reattest") is True
          for aid in (control_agent_id, sitea_agent_id, siteb_agent_id)
      ), (known_ids, control_agent_id, sitea_agent_id, siteb_agent_id)

      def register_entry(parent_id, selectors, spiffe_id, dns_names=()):
          sel_args = " ".join(f"-selector '{s}'" for s in selectors)
          dns_args = " ".join(f"-dns '{d}'" for d in dns_names)
          control.succeed(
              f"spire-server entry create -socketPath ${adminSocket} -parentID '{parent_id}' {sel_args} {dns_args} -spiffeID '{spiffe_id}'"
          )

      register_entry(control_agent_id, ["systemd:id:chobits-directory.service"], "spiffe://${trustDomain}/directory", ["directory.control", "control", "localhost"])
      register_entry(sitea_agent_id, ["systemd:id:chobits.service"], "spiffe://${trustDomain}/site/site-a", ["site-a.internal", "siteA", "localhost"])
      register_entry(sitea_agent_id, ["systemd:id:babylon.service"], "spiffe://${trustDomain}/site/site-a/share", ["site-a.internal", "siteA", "localhost"])
      register_entry(sitea_agent_id, ["systemd:id:aigis.service"], "spiffe://${trustDomain}/site/site-a/workspace", ["site-a.internal", "siteA", "localhost"])
      register_entry(sitea_agent_id, ["unix:user:roguesite"], "spiffe://${trustDomain}/site/site-a", ["roguesite.site-a"])
      register_entry(siteb_agent_id, ["systemd:id:chobits.service"], "spiffe://${trustDomain}/site/site-b", ["site-b.internal", "siteB", "localhost"])
      register_entry(siteb_agent_id, ["systemd:id:babylon.service"], "spiffe://${trustDomain}/site/site-b/share", ["site-b.internal", "siteB", "localhost"])
      register_entry(siteb_agent_id, ["systemd:id:aigis.service"], "spiffe://${trustDomain}/site/site-b/workspace", ["site-b.internal", "siteB", "localhost"])

      control.succeed("systemctl reset-failed chobits-directory.service || true")
      control.succeed("systemctl restart chobits-directory.service")
      control.wait_for_unit("chobits-directory.service")
      control.wait_for_open_port(8700)

      for vm, units in [
          (siteA, ["chobits.service", "babylon.service", "aigis.service", "chobits-worker@codex.service"]),
          (siteB, ["chobits.service", "babylon.service", "aigis.service", "chobits-worker@codex.service"]),
      ]:
          vm.succeed(f"systemctl reset-failed {' '.join(units)} || true")
          vm.succeed(f"systemctl restart {' '.join(units)}")
          for u in units:
              vm.wait_for_unit(u)
          for port in (8787, 8788, 8790, 8791, 8793):
              vm.wait_for_open_port(port)
          vm.wait_for_file("/run/chobits/proxy/http.sock")
          vm.wait_for_file("/run/chobits/admin.sock")
          vm.wait_until_succeeds(
              "curl -fsS http://127.0.0.1:8787/readyz | jq -e '.ready == true and .status == \"ready\" and .database == \"ok\" and .share == \"ok\" and .workspace == \"ok\"'",
              timeout=30,
          )
      print("  [ok] All SPIFFE-authenticated services came up")

      print("=== Scene 2: Verify SPIFFE mTLS rejects spoofed directory publish, peer thread ops, & exposed worker/local routes ===")
      siteA.succeed("mkdir -p /tmp/roguesite && chmod 0755 /tmp/roguesite && chown roguesite /tmp/roguesite")
      siteA.succeed("su -s /bin/sh roguesite -c 'spire-agent api fetch x509 -socketPath ${agentSocket} -write /tmp/roguesite'")

      directory_url = "https://control:8700/fed/v1/directory/resources"
      code, denial = siteA.execute(f"curl -sS --cacert /tmp/spire-bundle.pem {directory_url} 2>&1")
      assert code != 0 and "certificate required" in denial.lower(), denial
      authenticated, _ = https_api(siteA, "GET", directory_url,
                                   cert="/tmp/roguesite/svid.0.pem", key="/tmp/roguesite/svid.0.key")
      assert authenticated == 200

      st_dir, _ = https_api(
          siteA,
          "POST",
          "https://control:8700/fed/v1/directory/resources",
          {
              "address": "codex-deploy@site-b",
              "site_id": "site-b",
              "kind": "service",
              "description": "Spoofed",
              "capabilities": {},
              "site_endpoint": "https://siteA:8788",
              "site_public_key": "fake",
              "refreshed_at": "2026-01-01T00:00:00Z",
          },
          cert="/tmp/roguesite/svid.0.pem",
          key="/tmp/roguesite/svid.0.key",
          expect_ok=False,
      )
      assert st_dir == 403, f"Expected 403 for spoofed directory publish, got {st_dir}"

      st_unauth, _ = https_api(siteA, "POST", "https://siteB:8788/fed/v1/peer/threads/submit", {}, expect_ok=False)
      assert st_unauth == 403, f"Expected 403 for unauthenticated peer thread submit, got {st_unauth}"

      st_hdr, _ = https_api(
          siteA,
          "POST",
          "https://siteB:8788/fed/v1/peer/threads/invite",
          {},
          headers={"x-chobits-peer-site": "site-c"},
          cert="/tmp/roguesite/svid.0.pem",
          key="/tmp/roguesite/svid.0.key",
          expect_ok=False,
      )
      assert st_hdr == 403, f"Expected 403 for mismatched peer header, got {st_hdr}"

      st_wk, _ = https_api(
          siteA,
          "POST",
          "https://siteB:8788/fed/v1/worker/claim",
          {
              "worker_id": "rogue",
              "worker_instance_id": "11111111-1111-4111-8111-111111111111",
              "harness": "codex-deploy",
              "supports_steer": False,
              "lease_seconds": 30,
              "wait_ms": 0,
          },
          cert="/tmp/roguesite/svid.0.pem",
          key="/tmp/roguesite/svid.0.key",
          expect_ok=False,
      )
      assert st_wk == 404, f"Expected 404 for worker claim on peer listener, got {st_wk}"
      siteA.succeed("curl -fsS http://127.0.0.1:8787/fed/v1/site")
      code, _ = siteB.execute("curl -sS --max-time 2 http://siteA:8787/fed/v1/site")
      assert code in (7, 28), f"Expected connection refused or timeout, got curl exit {code}"
      print("  [ok] Split-listener SPIFFE rejections passed")

      # Positive controls in the same VM as the harness. A missing executable or an
      # unrelated exception must never count as evidence of a masked socket.
      siteB.succeed("test -S ${agentSocket} && test ${agentSocket} = /run/spire/agent/public/api.sock")
      siteB.succeed("mkdir -p /run/openbao && touch /run/openbao/probe && runuser -u chobits-worker -- test -r /run/openbao/probe")
      # Verify dedicated chobits-worker account has zero access to core DB, blobs, or keys even outside bwrap.
      assert siteB.succeed("systemctl show -p User --value chobits-worker@codex.service").strip() == "chobits-worker"
      siteB.fail("runuser -u chobits-worker -- test -r /var/lib/chobits/site.db")
      siteB.fail("runuser -u chobits-worker -- ls /var/lib/chobits/blobs")
      siteB.fail("runuser -u chobits-worker -- test -r /var/lib/chobits/credentials/site-ml-dsa-44.key")
      siteB.succeed("pid=$(systemctl show -p MainPID --value chobits-worker@codex) && "
                    "grep -zqx BAO_TOKEN=test-only-canary /proc/$pid/environ")

      print("=== Scene 3: Publish resources, cross-site Execution Gate release, & bwrap sandbox SPIRE isolation ===")
      _, ops = local_api(siteA, "POST", "/fed/v1/users/map", {
          "name": "ops",
          "displayName": "Ops Admin",
      })
      siteA.succeed("chobits person admin ops --admin-socket /run/chobits/admin.sock --non-interactive")
      local_api(siteA, "POST", "/fed/v1/directory/publish", {
          "address": "planner@site-a",
          "kind": "agent",
          "description": "Planner on Site A",
          "capabilities": {"harness": "codex-planner"},
      })
      local_api(siteB, "POST", "/fed/v1/users/map", {
          "name": "secadmin",
          "displayName": "Security Admin",
      })
      siteB.succeed("chobits person admin secadmin --admin-socket /run/chobits/admin.sock --non-interactive")
      local_api(siteB, "POST", "/fed/v1/directory/publish", {
          "address": "codex-deploy@site-b",
          "kind": "service",
          "description": "Privileged deploy service on Site B",
          "capabilities": {"harness": "codex-deploy"},
      })

      pairing = json.loads(siteA.succeed("chobits peer pair https://siteB:8788 --admin-socket /run/chobits/admin.sock"))
      assert pairing["status"] == "approved", pairing
      admin_b_hdrs = {"x-auth-issuer": "https://keycloak.demo/realms/ops", "x-auth-subject": "sec-admin"}
      _, t_b_anchor = local_api(siteB, "POST", "/fed/v1/threads", {
          "title": "Sandbox isolation probe",
      }, headers=admin_b_hdrs)
      _, deploy = local_api(siteB, "POST", "/fed/v1/studio/agents", {
          "threadId": t_b_anchor["id"],
          "name": "deployer",
          "workerAddress": "codex-deploy@site-b",
          "sandboxMode": "workspace-write",
      }, headers=admin_b_hdrs)
      # The agent stays bound to the thread it was created in. The human joins from A.
      home_id = t_b_anchor["id"]
      assert deploy["threadId"] == home_id and deploy["homeSite"] == "site-b"
      _, inv = local_api(siteB, "POST", f"/fed/v1/threads/{home_id}/invitations", {
          "invitee": ops["address"], "role": "talk", "discloseHistoryConfirmed": True,
      })
      inv_id = inv["invitationId"]
      wait_for("remote invitation", lambda: any(
          i["invitationId"] == inv_id and i["status"] == "pending"
          for i in local_api(siteA, "GET", "/fed/v1/invitations")[1]
      ))
      _, accepted = local_api(siteA, "POST", f"/fed/v1/invitations/{inv_id}/decide", {"decision": "accept"})
      assert accepted["status"] == "accepted", accepted
      thread_id = accepted["threadLocalId"]
      body = f"@{deploy['address']} [PROBE_SANDBOX]"
      local_api(siteA, "POST", f"/fed/v1/threads/{thread_id}/posts", {"body": body})
      probe = wait_for("authenticated remote post at home", lambda: next((
          p for p in local_api(siteB, "GET", f"/fed/v1/threads/{home_id}/posts")[1]
          if p["author"] == ops["address"] and p["body"] == body
      ), None))
      probe_seq = probe["seq"]
      holds = wait_for("independent agent and worker holds", lambda:
                       local_api(siteB, "GET", "/fed/v1/gate/holds?status=pending")[1])
      assert len(holds) == 2 and len({h["wakeId"] for h in holds}) == 1, holds
      for hold in holds:
          assert hold["thread"] == {"home_site": "site-b", "thread_id": home_id}
          assert hold["triggerPostSeq"] == probe_seq and hold["requesterAddress"] == ops["address"]
          assert hold["targetAddress"] == deploy["address"] and hold["status"] == "pending"
          assert not any(p["author"] == deploy["address"] for p in
                         local_api(siteB, "GET", f"/fed/v1/threads/{home_id}/posts")[1])
          _, decision = local_api(siteB, "POST", f"/fed/v1/gate/holds/{hold['id']}/decision", {
              "action": "release", "wakeId": hold["wakeId"],
              "authorizedInputHash": hold["authorizedInputHash"], "permissionCeiling": hold["permissionCeiling"],
          })
          assert decision["status"] == "released" and decision["releasedHoldIds"] == [hold["id"]], decision

      def result_text():
          def found():
              posts_resp = local_api(siteA, "GET", f"/fed/v1/threads/{thread_id}/posts")[1]
              posts = posts_resp if isinstance(posts_resp, list) else []
              for p in posts:
                  if p.get("author") == deploy["address"] and p.get("inReplyTo") == probe_seq:
                      return p["body"]
              return None
          return wait_for(f"verified deployer reply in thread {thread_id}", found)

      probe_json = json.loads(result_text())
      assert probe_json["spire_entries"] == [], f"SPIRE sockets leaked inside bwrap sandbox: {probe_json}"
      assert probe_json["leaked_envs"] == [], f"Secret env vars leaked inside bwrap sandbox: {probe_json}"
      assert probe_json["probe_id"] == "site-worker-site-b", probe_json
      assert probe_json["socket_hidden"] and not probe_json["canary_visible"], probe_json
      print(f"  [ok] bwrap sandbox isolated `/run/spire` and secret envs: {probe_json}")
      print("=== SPIFFE NixOS multi-VM zero-trust suite passed! ===")
    '';
}
