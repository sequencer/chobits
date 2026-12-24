# Multi-VM NixOS Zero-Trust integration test for Chobits + decoupled `chobits-bao-mcp` / `chobits-bao-gate`:
#   - SPIRE 1.16.0 `sshpop` node attestation + `systemd:id:` kernel workload attestation
#   - OpenBao 2.7.3 (test-local override fixing openbao#4499 / PR #4510 single-use unwrap)
#   - SPIFFE mTLS across `chobits-directory`, `chobits` peering, workers (no static tokens), & `chobits-bao-gate`
#   - Standalone `chobits-bao-mcp` daemon holding the OpenBao identity (`siteB` worker configures MCP URL only)
#   - `bubblewrap` sandbox isolation (`/run/spire` & `/run/openbao` masked; secret env vars scrubbed)
#   - Dual human approval gates: Chobits `fed_holds` (Gate 1) + OpenBao `control_group` -> IM (Gate 2)
{
  pkgs,
  chobitsPkg,
  workersPkg,
  chobitsModule,
  workerModule,
  baoModule,
}:

let
  trustDomain = "chobits.internal";

  # Upgrade OpenBao strictly within this VM test to pick up [GH-4510] (openbao/openbao#4499).
  upgradeOpenbao =
    pkg:
    pkg.overrideAttrs (_finalAttrs: prevAttrs: {
      version = "2.7.3";
      src = pkgs.fetchFromGitHub {
        owner = "openbao";
        repo = "openbao";
        tag = "v2.7.3";
        hash = "sha256-gUF25hjy6DOAqjlMhUvyzhu8rhSU5eQm6qhxI8KVp1o=";
      };
      vendorHash = "sha256-cc3sKhXlgYNmKYAVZp6uR1l3IEQbPkVNb2jfdnLV1VY=";
      goModules = prevAttrs.goModules.overrideAttrs {
        outputHash = "sha256-cc3sKhXlgYNmKYAVZp6uR1l3IEQbPkVNb2jfdnLV1VY=";
      };
    });

  testCerts = pkgs.runCommand "chobits-spiffe-bao-test-certs" {
    nativeBuildInputs = [ pkgs.openssh pkgs.openssl ];
  } ''
    mkdir -p "$out"

    # 1. OpenSSH Host CA + per-VM host certificates for SPIRE `sshpop` node attestation
    ssh-keygen -t ed25519 -N "" -C "chobits-ssh-ca" -f "$out/ssh-ca"
    chmod 0644 "$out/ssh-ca.pub"

    for host in control siteA siteB; do
      ssh-keygen -t ed25519 -N "" -C "$host" -f "$out/$host-ssh-key"
      ssh-keygen -s "$out/ssh-ca" -I "$host" -h -n "$host" -V +3650d "$out/$host-ssh-key.pub"
    done

    # 2. TLS CA & server cert for OpenBao HTTPS listener (`https://control:8200`)
    openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
      -keyout "$out/bao-ca.key" -out "$out/bao-ca.crt" \
      -subj "/CN=Chobits Bao Test CA" \
      -addext "basicConstraints=critical,CA:TRUE" \
      -addext "keyUsage=critical,keyCertSign,cRLSign"

    cat > bao-server.ext <<'EOF'
basicConstraints = CA:FALSE
keyUsage = critical, digitalSignature, keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = DNS:control,DNS:localhost,IP:127.0.0.1
EOF

    openssl req -newkey rsa:2048 -nodes \
      -keyout "$out/bao-server.key" -out bao-server.csr \
      -subj "/CN=control"
    openssl x509 -req -in bao-server.csr \
      -CA "$out/bao-ca.crt" -CAkey "$out/bao-ca.key" -CAcreateserial \
      -out "$out/bao-server.crt" -days 3650 -extfile bao-server.ext
  '';

  mockCodex = pkgs.writers.writePython3Bin "mock-codex" { flakeIgnore = [ "E501" "E302" "E305" ]; } ''
    import json
    import os
    import pathlib
    import subprocess
    import sys
    import threading
    import urllib.error
    import urllib.request
    import uuid

    codex_home = os.environ.get("CODEX_HOME") or "/tmp"
    state_path = pathlib.Path(codex_home) / "mock-codex-state.json"
    harness_name = os.environ.get("CHOBITS_HARNESS_NAME", "codex")

    def parse_mcp_url():
        args = sys.argv[1:]
        for i, a in enumerate(args):
            if a == "-c" and i + 1 < len(args) and args[i + 1].startswith("mcp_servers.chobits_bao.url="):
                raw = args[i + 1].split("=", 1)[1].strip()
                if (raw.startswith('"') and raw.endswith('"')) or (raw.startswith("'") and raw.endswith("'")):
                    return raw[1:-1]
                return raw
        return None

    mcp_url = parse_mcp_url()

    def mcp_rpc(msg):
        req = urllib.request.Request(
            mcp_url,
            data=json.dumps(msg).encode("utf-8"),
            headers={
                "Content-Type": "application/json",
                "Accept": "application/json, text/event-stream",
            },
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=65) as resp:
            raw = resp.read().decode("utf-8").strip()
            return json.loads(raw) if raw else None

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
            bao_entries = os.listdir("/run/openbao") if os.path.exists("/run/openbao") else []
            leaked = [
                k for k in sorted(os.environ.keys())
                if any(tok in k for tok in ("SPIFFE", "BAO_TOKEN", "CHOBITS_BAO", "CHOBITS_MCP", "CHOBITS_WORKER_TOKEN"))
            ]
            spiffe_rc = -1
            try:
                proc = subprocess.run(
                    ["spire-agent", "api", "fetch", "x509", "-output", "json", "-socketPath", "/run/spire/agent/public/api.sock"],
                    capture_output=True,
                    timeout=5,
                )
                spiffe_rc = proc.returncode
            except Exception:
                spiffe_rc = -2
            return json.dumps({
                "spire_entries": spire_entries,
                "bao_entries": bao_entries,
                "leaked_envs": leaked,
                "spiffe_fetch_rc": spiffe_rc,
            })

        if "[MCP_EXEC:" in prompt_text:
            reason = prompt_text.split("[MCP_EXEC:", 1)[1].split("]", 1)[0]
            if not mcp_url:
                return f"[{harness_name}] [mcp-error:missing-mcp-url]"
            try:
                mcp_rpc({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}})
                mcp_rpc({"jsonrpc": "2.0", "method": "notifications/initialized"})
                tools_resp = mcp_rpc({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
                names = [t["name"] for t in tools_resp["result"]["tools"]]
                if "bao_list" not in names or "bao_exec" not in names:
                    return f"[{harness_name}] [mcp-error:unexpected-tools:{names}]"
                cat_resp = mcp_rpc({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": {"name": "bao_list", "arguments": {}},
                })
                if cat_resp["result"].get("isError"):
                    return f"[{harness_name}] [mcp-error:list:{cat_resp['result']}]"
                entries = cat_resp["result"]["structuredContent"]["entries"]
                match = next(
                    (e for e in entries if (e.get("custom_metadata") or {}).get("description") == "Production deploy token"),
                    None,
                )
                if not match:
                    return f"[{harness_name}] [mcp-error:catalog-missing:{entries}]"
                field = (match.get("custom_metadata") or {}).get("field", "token")
                exec_resp = mcp_rpc({
                    "jsonrpc": "2.0",
                    "id": 4,
                    "method": "tools/call",
                    "params": {
                        "name": "bao_exec",
                        "arguments": {
                            "argv": [
                                "python3",
                                "-c",
                                "import hashlib, os; s = os.environ['DEPLOY_TOKEN']; print('sha256=' + hashlib.sha256(s.encode()).hexdigest()[:16] + ' leak=' + s)",
                            ],
                            "reason": reason,
                            "env_secrets": {"DEPLOY_TOKEN": f"{match['path']}#{field}"},
                        },
                    },
                })
                res = exec_resp["result"]
                if res.get("isError"):
                    txt = res.get("content", [{}])[0].get("text", "")
                    return f"[{harness_name}] [mcp-error:{txt}]"
                stdout = res["structuredContent"]["stdout"].strip()
                return f"[{harness_name}] [mcp-exec-ok:{stdout}]"
            except Exception as e:
                return f"[{harness_name}] [mcp-error:exc:{e}]"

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

  mockImServer = pkgs.writers.writePython3Bin "mock-im-server" { flakeIgnore = [ "E501" "E302" "E305" ]; } ''
    import http.server
    import json
    import sys
    import threading

    cards = []
    lock = threading.Lock()

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, fmt, *args):
            sys.stderr.write(f"[mock-im] {fmt % args}\n")

        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            body = json.loads(self.rfile.read(length) or b"{}")
            if self.path == "/webhook":
                with lock:
                    cards.append(body)
                self.send_response(200)
                self.end_headers()
                return
            self.send_response(404)
            self.end_headers()

        def do_GET(self):
            if self.path == "/cards":
                with lock:
                    raw = json.dumps(cards).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)
                return
            self.send_response(404)
            self.end_headers()

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 8795), Handler)
    sys.stderr.write("[mock-im] listening on http://127.0.0.1:8795\n")
    server.serve_forever()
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
      mcpServers ? [ ],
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

    # Normal Unix users used to test unapproved/forged caller rejections via real SPIRE SVIDs.
    users.users.roguesite = {
      isNormalUser = true;
      group = "users";
    };
    users.users.unregistered = {
      isNormalUser = true;
      group = "users";
    };

    environment.etc."chobits/bao-ca.crt".source = "${testCerts}/bao-ca.crt";
    environment.etc."chobits/worker-token" = {
      text = "spiffe-vm-worker-secret-${siteId}\n";
      mode = "0400";
    };

    systemd.tmpfiles.rules = [
      "d /var/tmp/mock-codex 0700 chobits chobits -"
    ];

    # Start workers once, after the test has registered the SPIRE identities.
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

      spiffe = {
        enable = true;
        trustDomains = [ trustDomain ];
        autoAcceptPeers = [ "spiffe://${trustDomain}/site/site-a" ];
      };

      worker = {
        enable = true;
        workersPackage = workersPkg;
        instances = [ ];
        harnessPackages = [ mockCodex ];
        extraEnvironment = {
          CHOBITS_CODEX_BIN = "${mockCodex}/bin/mock-codex";
          CODEX_HOME = "/var/tmp/mock-codex";
        };
      };

      settings = {
        worker =
          {
            harness_name = harnessName;
            poll_interval_ms = 150;
          }
          // pkgs.lib.optionalAttrs (mcpServers != [ ]) {
            mcp.servers = mcpServers;
          };
        sandbox = {
          bwrap_bin = "${pkgs.bubblewrap}/bin/bwrap";
          mask_paths = [
            "/run/spire"
            "/run/openbao"
          ];
          harness_state_dirs = [ "/var/tmp/mock-codex" ];
        };
      };
    };
  };
in
pkgs.testers.runNixOSTest {
  name = "chobits-spiffe-openbao";

  nodes = {
    control = { config, ... }: {
      imports = [ chobitsModule baoModule (sshAgentModule "control") ];

      environment.systemPackages = [ pkgs.curl pkgs.jq pkgs.python3 pkgs.spire.server pkgs.spire.agent ];
      security.pki.certificateFiles = [ "${testCerts}/bao-ca.crt" ];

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

      services.openbao = {
        enable = true;
        package = upgradeOpenbao (pkgs.openbao.override { withUi = false; });
        settings = {
          ui = false;
          unsafe_allow_api_audit_creation = true;
          listener.default = {
            type = "tcp";
            address = "0.0.0.0:8200";
            tls_cert_file = "${testCerts}/bao-server.crt";
            tls_key_file = "${testCerts}/bao-server.key";
            tls_disable_client_certs = false;
          };
          cluster_addr = "https://127.0.0.1:8201";
          api_addr = "https://control:8200";
          storage.raft.path = "/var/lib/openbao";
        };
      };
      networking.firewall.allowedTCPPorts = [ 8200 ];

      environment.variables = {
        BAO_ADDR = "https://control:8200";
      };

      environment.etc."chobits/bao-ca.crt".source = "${testCerts}/bao-ca.crt";
      environment.etc."chobits/gate-decision-token" = {
        text = "human-im-decision-secret\n";
        mode = "0400";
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

      services.chobits-bao-gate = {
        enable = true;
        package = chobitsPkg;
        listenAddress = "0.0.0.0";
        port = 8790;
        auditListenAddress = "127.0.0.1:8791";
        openFirewall = true;
        openbaoUrl = "https://control:8200";
        openbaoCertRole = "bao-gate";
        openbaoCaCertFile = "/etc/chobits/bao-ca.crt";
        imWebhookUrl = "http://127.0.0.1:8795/webhook";
        publicUrl = "https://control:8790";
        decisionTokenFile = "/etc/chobits/gate-decision-token";
        spiffe = {
          enable = true;
          trustDomains = [ trustDomain ];
        };
      };

      systemd.services.mock-im-server = {
        description = "Mock Slack/Telegram IM webhook receiver";
        after = [ "network.target" ];
        wantedBy = [ "multi-user.target" ];
        serviceConfig = {
          DynamicUser = true;
          ExecStart = "${mockImServer}/bin/mock-im-server";
          Restart = "on-failure";
        };
      };
    };

    siteA = mkChobitsSite {
      siteId = "site-a";
      hostName = "siteA";
      harnessName = "codex-planner";
    };

    siteB = { ... }: {
      imports = [
        baoModule
        (mkChobitsSite {
          siteId = "site-b";
          hostName = "siteB";
          harnessName = "codex-deploy";
          mcpServers = [
            {
              name = "chobits_bao";
              url = "http://127.0.0.1:8792/mcp";
              tool_timeout_secs = 210;
            }
          ];
        })
      ];

      services.chobits-bao-mcp = {
        enable = true;
        package = chobitsPkg;
        port = 8792;
        openbaoUrl = "https://control:8200";
        openbaoCertRole = "site-b-bao-mcp";
        openbaoCaCertFile = "/etc/chobits/bao-ca.crt";
        gateUrl = "https://control:8790";
        allowedPrefixes = [ "secret/data/prod/" ];
        approvalTimeoutSecs = 60;
        callerId = "site-b-bao-mcp";
        extraPackages = [ pkgs.bubblewrap pkgs.python3 ];
        spiffe = {
          enable = true;
          trustDomains = [ trustDomain ];
        };
      };
    };
  };

  testScript =
    { nodes, ... }:
    let
      adminSocket = nodes.control.services.spire.server.settings.server.socket_path;
      agentSocket = nodes.siteA.services.spire.agent.settings.agent.socket_path;
      deployPolicyFile = pkgs.writeText "deploy-policy.hcl" ''
        path "secret/data/prod/*" {
          capabilities = ["read"]
          control_group {
            ttl = "10m"
            factor "human_review" {
              controlled_capabilities = ["read"]
              identity {
                group_names = ["human-approvers"]
                approvals   = 1
              }
            }
          }
        }
        path "secret/metadata/prod" {
          capabilities = ["list"]
        }
        path "secret/metadata/prod/*" {
          capabilities = ["list", "read"]
        }
        path "sys/control-group/request" {
          capabilities = ["update"]
        }
        path "sys/wrapping/unwrap" {
          capabilities = ["update"]
        }
      '';
      gatePolicyFile = pkgs.writeText "gate-policy.hcl" ''
        path "sys/control-group/request" {
          capabilities = ["update"]
        }
        path "sys/control-group/authorize" {
          capabilities = ["update"]
        }
        path "auth/token/revoke-accessor" {
          capabilities = ["update"]
        }
      '';
    in
    ''
      import hashlib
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

      print("=== Scene 1: Boot control (SPIRE 1.16.0 sshpop + OpenBao 2.7.3 overlay), unseal Bao & verify enrollment gate ===")
      control.start()
      control.wait_for_unit("spire-server.service")
      control.wait_until_succeeds("spire-server healthcheck -socketPath ${adminSocket}", timeout=30)
      control.wait_for_unit("spire-agent.service")
      control.wait_until_succeeds("spire-agent healthcheck -socketPath ${agentSocket}", timeout=30)
      control.wait_for_unit("openbao.service")
      control.wait_for_open_port(8200)
      control.wait_for_unit("mock-im-server.service")
      control.wait_for_open_port(8795)

      bao_ver = control.succeed("bao --version")
      assert "2.7.3" in bao_ver, f"Expected OpenBao 2.7.3 overlay, got: {bao_ver}"
      print(f"  [ok] OpenBao version verified: {bao_ver.strip()}")

      # Export SPIRE trust bundle out-of-band to siteA and siteB before starting spire-agent.
      bundle_pem = control.succeed("spire-server bundle show -socketPath ${adminSocket}")
      bundle_write_py = f"open('/tmp/spire-bundle.pem', 'w').write({bundle_pem!r})"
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

      # Unapproved workload on an attested node gets ZERO SVIDs before entry creation!
      siteA.fail("su -s /bin/sh unregistered -c 'spire-agent api fetch x509 -socketPath ${agentSocket}'")

      # Inspect attested sshpop agents on spire-server.
      agents_out = wait_for("3 attested sshpop agents in spire-server", lambda: (
          lambda lst: lst if len(lst) == 3 else None
      )(json.loads(control.succeed("spire-server agent list -socketPath ${adminSocket} -output json")).get("agents", [])))

      # Compute urlSafeSSHFingerprintSHA256 from each VM's SSH host certificate and verify
      # all 3 nodes attested via `sshpop` with `can_reattest = true`.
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

      # Admin "approves" workloads by creating SPIRE registration entries pinned to each node's parentID.
      def register_entry(parent_id, selectors, spiffe_id, dns_names=()):
          sel_args = " ".join(f"-selector '{s}'" for s in selectors)
          dns_args = " ".join(f"-dns '{d}'" for d in dns_names)
          control.succeed(
              f"spire-server entry create -socketPath ${adminSocket} -parentID '{parent_id}' {sel_args} {dns_args} -spiffeID '{spiffe_id}'"
          )

      register_entry(control_agent_id, ["systemd:id:chobits-directory.service"], "spiffe://${trustDomain}/directory", ["directory.control", "control", "localhost"])
      register_entry(control_agent_id, ["systemd:id:chobits-bao-gate.service"], "spiffe://${trustDomain}/bao-gate", ["bao-gate.control", "control", "localhost"])

      register_entry(sitea_agent_id, ["systemd:id:chobits.service"], "spiffe://${trustDomain}/site/site-a", ["site-a.internal", "siteA", "localhost"])
      # Probe identity for real-SVID zero-trust negative tests:
      register_entry(sitea_agent_id, ["unix:user:roguesite"], "spiffe://${trustDomain}/site/site-a", ["roguesite.site-a"])

      register_entry(siteb_agent_id, ["systemd:id:chobits.service"], "spiffe://${trustDomain}/site/site-b", ["site-b.internal", "siteB", "localhost"])
      register_entry(siteb_agent_id, ["systemd:id:chobits-bao-mcp.service"], "spiffe://${trustDomain}/bao-mcp/site-b", ["bao-mcp.site-b"])

      # Unseal OpenBao 2.7.3 and configure auth/cert + control_group policies BEFORE starting chobits-bao-gate!
      init_out = json.loads(control.succeed("bao operator init -format=json -key-shares=1 -key-threshold=1"))
      control.succeed(f"bao operator unseal {init_out['unseal_keys_b64'][0]}")
      control.succeed(f"bao login {init_out['root_token']}")

      control.succeed("bao secrets enable -path=secret kv-v2")
      control.succeed("bao kv put secret/prod/deploy-token token=super-secret-prod-deploy-273")
      control.succeed("bao kv metadata put -mount=secret -custom-metadata=description='Production deploy token' -custom-metadata=field=token prod/deploy-token")
      control.succeed(f"python3 -c {shlex.quote(bundle_write_py)}")
      control.succeed("bao auth enable cert")
      cert_accessor = json.loads(control.succeed("bao auth list -format=json"))["cert/"]["accessor"]

      control.succeed("bao policy write deploy-worker-policy ${deployPolicyFile}")
      control.succeed("bao policy write bao-gate-policy ${gatePolicyFile}")

      control.succeed(
          "bao write auth/cert/certs/site-b-bao-mcp "
          "certificate=@/tmp/spire-bundle.pem "
          "allowed_uri_sans='spiffe://${trustDomain}/bao-mcp/site-b' "
          "allowed_common_names='bao-mcp.site-b' "
          "token_policies='deploy-worker-policy' "
          "token_ttl='15m'"
      )
      control.succeed(
          "bao write auth/cert/certs/bao-gate "
          "certificate=@/tmp/spire-bundle.pem "
          "allowed_uri_sans='spiffe://${trustDomain}/bao-gate' "
          "allowed_common_names='bao-gate.control' "
          "token_policies='bao-gate-policy' "
          "token_ttl='15m'"
      )

      gate_entity = json.loads(control.succeed("bao write -format=json identity/entity name=bao-gate-entity policies=bao-gate-policy"))
      gate_entity_id = gate_entity["data"]["id"]
      control.succeed(f"bao write identity/entity-alias name=bao-gate.control mount_accessor={cert_accessor} canonical_id={gate_entity_id}")
      control.succeed(f"bao write identity/group name=human-approvers member_entity_ids={gate_entity_id}")

      # Restart SPIFFE-dependent services now that registration entries exist.
      control.succeed("systemctl reset-failed chobits-directory.service chobits-bao-gate.service || true")
      control.succeed("systemctl restart chobits-directory.service chobits-bao-gate.service")
      control.wait_for_unit("chobits-directory.service")
      control.wait_for_open_port(8700)
      control.wait_for_unit("chobits-bao-gate.service")
      control.wait_for_open_port(8790)
      control.wait_for_open_port(8791)

      # Enable synchronous OpenBao HTTP audit device AFTER chobits-bao-gate is listening on :8791.
      control.succeed("bao audit enable http uri=http://127.0.0.1:8791/bao/audit hmac_accessor=false")

      for vm, units in [
          (siteA, ["chobits.service", "chobits-worker@codex.service"]),
          (siteB, ["chobits.service", "chobits-bao-mcp.service", "chobits-worker@codex.service"]),
      ]:
          vm.succeed(f"systemctl reset-failed {' '.join(units)} || true")
          vm.succeed(f"systemctl restart {' '.join(units)}")
          for u in units:
              vm.wait_for_unit(u)
          vm.wait_for_open_port(8787)
          vm.wait_for_open_port(8788)
          vm.wait_for_file("/run/chobits/proxy/http.sock")
          vm.wait_for_file("/run/chobits/admin.sock")
      siteB.wait_for_open_port(8792)
      print("  [ok] All SPIFFE-authenticated services came up")

      print("=== Scene 2: Verify SPIFFE mTLS rejects spoofed directory publish, peer inbox, & exposed worker/local routes ===")
      # Fetch a real client SVID on siteA as `roguesite` (/site/site-a).
      siteA.succeed("mkdir -p /tmp/roguesite && chmod 0755 /tmp/roguesite && chown roguesite /tmp/roguesite")
      siteA.succeed("su -s /bin/sh roguesite -c 'spire-agent api fetch x509 -socketPath ${agentSocket} -write /tmp/roguesite'")

      # 2a. Unauthenticated client fails TLS handshake against chobits-directory (:8700).
      siteA.fail("curl -sS --cacert /tmp/spire-bundle.pem https://control:8700/fed/v1/directory/resources")

      # 2b. `site-a` SVID trying to spoof-publish `deploy@site-b` into chobits-directory -> 403!
      st_dir, _ = https_api(
          siteA,
          "POST",
          "https://control:8700/fed/v1/directory/resources",
          {
              "address": "deploy@site-b",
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

      # 2c. Unauthenticated caller to /fed/v1/inbox -> 403 before parsing!
      st_unauth, _ = https_api(siteA, "POST", "https://siteB:8788/fed/v1/inbox", {}, expect_ok=False)
      assert st_unauth == 403, f"Expected 403 for unauthenticated peer inbox, got {st_unauth}"

      # 2d. `site-a` SVID claiming x-chobits-peer-site: site-c -> 403!
      st_hdr, _ = https_api(
          siteA,
          "POST",
          "https://siteB:8788/fed/v1/inbox",
          {},
          headers={"x-chobits-peer-site": "site-c"},
          cert="/tmp/roguesite/svid.0.pem",
          key="/tmp/roguesite/svid.0.key",
          expect_ok=False,
      )
      assert st_hdr == 403, f"Expected 403 for mismatched peer header, got {st_hdr}"

      # 2e. Worker endpoints are not exposed on the peer mTLS listener (:8788 -> 404), and local listener (:8787) is loopback-only!
      st_wk, _ = https_api(
          siteA,
          "POST",
          "https://siteB:8788/fed/v1/worker/claim",
          {"worker_id": "rogue", "harness": "codex-deploy"},
          cert="/tmp/roguesite/svid.0.pem",
          key="/tmp/roguesite/svid.0.key",
          expect_ok=False,
      )
      assert st_wk == 404, f"Expected 404 for worker claim on peer listener, got {st_wk}"
      siteB.fail("curl -sS --max-time 2 http://siteA:8787/fed/v1/site")
      print("  [ok] Split-listener SPIFFE rejections passed (directory spoof=403, inbox unauth/forged=403, worker on peer=404, local loopback-only)")

      print("=== Scene 3: Publish resources & prove bwrap sandbox blocks SPIRE socket + secret env vars ===")
      _, ops = local_api(siteA, "POST", "/fed/v1/users/map", {
          "issuer": "https://keycloak.demo/realms/ops",
          "subject": "ops-a",
          "local_name": "ops",
          "display_name": "Ops Admin",
      })
      siteA.succeed("chobits configure --domain site-a --state-dir /var/lib/chobits --admin ops --non-interactive")
      local_api(siteA, "POST", "/fed/v1/directory/publish", {
          "address": "planner@site-a",
          "kind": "conversation",
          "description": "Planner on Site A",
          "capabilities": {"harness": "codex-planner"},
      })
      local_api(siteB, "POST", "/fed/v1/users/map", {
          "issuer": "https://keycloak.demo/realms/ops",
          "subject": "sec-admin",
          "local_name": "secadmin",
          "display_name": "Security Admin",
      })
      siteB.succeed("chobits configure --domain site-b --state-dir /var/lib/chobits --admin secadmin --non-interactive")
      local_api(siteB, "POST", "/fed/v1/directory/publish", {
          "address": "deploy@site-b",
          "kind": "service",
          "description": "Privileged deploy service on Site B",
          "capabilities": {"harness": "codex-deploy"},
          "hold_inbound": True,
      })

      pairing = json.loads(siteA.succeed("chobits peer pair https://siteB:8788 --admin-socket /run/chobits/admin.sock"))
      assert pairing["status"] == "approved", pairing
      _, deploy = local_api(siteB, "POST", "/fed/v1/studio/agents", {
          "name": "deployer", "workerAddress": "deploy@site-b", "sandboxMode": "workspace-write",
          "initialPolicy": {
              "agent_address": "deployer", "access_mode": "mesh",
              "allow": [ops["address"]], "unmatched_action": "reject",
          },
      })
      local_api(siteB, "POST", "/fed/v1/gate/inbound-policy", {
          "target": deploy["address"], "hold_inbound": True,
      })
      admin_b_hdrs = {"x-auth-issuer": "https://keycloak.demo/realms/ops", "x-auth-subject": "sec-admin"}
      _, m_probe = local_api(
          siteA,
          "POST",
          "/fed/v1/messages",
          {
              "idempotency_key": "probe-sandbox-1",
              "to": [deploy["address"]],
              "kind": "job_request",
              "payload": {"text": "[PROBE_SANDBOX]", "harness": "codex-deploy"},
          },
      )
      hold_p = wait_for("hold for sandbox probe", lambda: local_api(siteB, "GET", "/fed/v1/gate/holds?status=pending")[1] or None)[0]
      local_api(siteB, "POST", f"/fed/v1/gate/holds/{hold_p['id']}/decision", {
          "action": "release",
          "revision": hold_p["revision"],
          "content_hash": hold_p["content_hash"],
          "recipients_hash": hold_p["recipients_hash"],
          "attachments_hash": hold_p["attachments_hash"],
      }, headers=admin_b_hdrs)

      def result_text(message):
          mid = message["message_id"]
          def verified():
              deliveries = local_api(siteA, "GET", f"/fed/v1/messages/{mid}")[1]["deliveries"]
              delivery = next(d for d in deliveries if d["recipient"] == deploy["address"])
              assert delivery["state"] not in ("failed", "rejected"), delivery
              return delivery["result_verified"] and delivery["state"] == "finished"

          wait_for(f"verified deployer result for {mid}", verified)
          _, mailbox = local_api(siteA, "GET", f"/fed/v1/conversations/{ops['address']}/mailbox")
          return next(m["payload"]["text"] for m in mailbox["entries"]
                      if m["kind"] == "result" and m["from"] == deploy["address"] and m["in_reply_to"] == mid)

      probe_json = json.loads(result_text(m_probe))
      assert probe_json["spire_entries"] == [], f"SPIRE sockets leaked inside bwrap sandbox: {probe_json}"
      assert probe_json["bao_entries"] == [], f"OpenBao dir leaked inside bwrap sandbox: {probe_json}"
      assert probe_json["leaked_envs"] == [], f"Secret env vars leaked inside bwrap sandbox: {probe_json}"
      assert probe_json["spiffe_fetch_rc"] != 0, f"Sandbox should not reach spire-agent socket: {probe_json}"
      print(f"  [ok] bwrap sandbox isolated `/run/spire`, `/run/openbao`, and secret envs: {probe_json}")

      print("=== Scene 4: Dual Gate + Embedded MCP (Chobits hold_inbound -> bao_list + bao_exec -> OpenBao 2.7.3 control_group -> IM Gate) ===")
      # 4a. Test DENY at Gate 2 (OpenBao IM gate) with MCP bao_list discovery + bao_exec argv telemetry.
      _, m_deny = local_api(
          siteA,
          "POST",
          "/fed/v1/messages",
          {
              "idempotency_key": "deploy-deny-1",
              "to": [deploy["address"]],
              "kind": "job_request",
              "payload": {"text": "[MCP_EXEC:Unauthorized dry-run]", "harness": "codex-deploy"},
          },
      )
      hold_d = wait_for("Gate 1 hold for deny job", lambda: local_api(siteB, "GET", "/fed/v1/gate/holds?status=pending")[1] or None)[0]
      local_api(siteB, "POST", f"/fed/v1/gate/holds/{hold_d['id']}/decision", {
          "action": "release",
          "revision": hold_d["revision"],
          "content_hash": hold_d["content_hash"],
          "recipients_hash": hold_d["recipients_hash"],
          "attachments_hash": hold_d["attachments_hash"],
      }, headers=admin_b_hdrs)

      card_deny = wait_for("IM webhook alert for deny job", lambda: (
          lambda cs: cs[0] if len(cs) >= 1 else None
      )(json.loads(control.succeed("curl -sS http://127.0.0.1:8795/cards"))))
      assert card_deny["request_path"] == "secret/data/prod/deploy-token", card_deny
      assert (card_deny.get("context") or {}).get("caller_id") == "site-b-bao-mcp", card_deny
      assert (card_deny.get("context") or {}).get("caller_spiffe_id") == "spiffe://${trustDomain}/bao-mcp/site-b", card_deny
      assert "python3" in (card_deny.get("context") or {}).get("argv", []), card_deny
      assert "wrapping_token" not in card_deny and "super-secret-prod-deploy-273" not in json.dumps(card_deny), card_deny

      gate_hdrs = {"Authorization": "Bearer human-im-decision-secret"}
      https_api(
          control,
          "POST",
          f"https://localhost:8790/gate/v1/requests/{card_deny['accessor']}/decision",
          {"action": "deny", "approver": "alice@telegram"},
          headers=gate_hdrs,
          cacert="/tmp/spire-bundle.pem",
      )
      denied_reply = result_text(m_deny)
      assert "[mcp-error:" in denied_reply, denied_reply
      print("  [ok] Denied credential request revoked accessor and failed MCP bao_exec immediately")

      # 4b. Test APPROVE at Gate 2 -> worker runs subprocess via bao_exec and redacts secret from output.
      _, m_ok = local_api(
          siteA,
          "POST",
          "/fed/v1/messages",
          {
              "idempotency_key": "deploy-ok-2",
              "to": [deploy["address"]],
              "kind": "job_request",
              "payload": {"text": "[MCP_EXEC:Production rollout]", "harness": "codex-deploy"},
          },
      )
      hold_ok = wait_for("Gate 1 hold for approved job", lambda: local_api(siteB, "GET", "/fed/v1/gate/holds?status=pending")[1] or None)[0]
      local_api(siteB, "POST", f"/fed/v1/gate/holds/{hold_ok['id']}/decision", {
          "action": "release",
          "revision": hold_ok["revision"],
          "content_hash": hold_ok["content_hash"],
          "recipients_hash": hold_ok["recipients_hash"],
          "attachments_hash": hold_ok["attachments_hash"],
      }, headers=admin_b_hdrs)

      card_ok = wait_for("IM webhook alert for approved job", lambda: (
          lambda cs: cs[1] if len(cs) >= 2 else None
      )(json.loads(control.succeed("curl -sS http://127.0.0.1:8795/cards"))))
      assert card_ok["context"]["caller_id"] == "site-b-bao-mcp", card_ok
      assert card_ok["context"]["reason"] == "Production rollout", card_ok
      assert "python3" in card_ok["context"].get("argv", []), card_ok
      https_api(
          control,
          "POST",
          f"https://localhost:8790/gate/v1/requests/{card_ok['accessor']}/decision",
          {"action": "approve", "approver": "alice@telegram"},
          headers=gate_hdrs,
          cacert="/tmp/spire-bundle.pem",
      )
      ok_reply = result_text(m_ok)
      expected_hash_prefix = hashlib.sha256(b"super-secret-prod-deploy-273").hexdigest()[:16]
      assert f"sha256={expected_hash_prefix}" in ok_reply, ok_reply
      assert "leak=[REDACTED]" in ok_reply, ok_reply
      assert "super-secret-prod-deploy-273" not in ok_reply, ok_reply
      print("  [ok] Approved MCP bao_exec ran with real secret and redacted raw value from agent output")

      print("=== Scene 5: Verify OpenBao 2.7.3 fixes openbao#4499 (control_group wrapping token is strictly single-use) ===")
      # Register a SPIRE test caller as `bao-mcp/site-b` on siteB, log in via OpenBao `auth/cert`, trigger wrap, authorize, and unwrap twice!
      register_entry(siteb_agent_id, ["unix:user:unregistered"], "spiffe://${trustDomain}/bao-mcp/site-b", ["bao-mcp.site-b"])
      siteB.succeed("mkdir -p /tmp/deploytest && chmod 0755 /tmp/deploytest && chown unregistered /tmp/deploytest")
      wait_for("unregistered SVID fetch for replay check", lambda: (
          siteB.execute("su -s /bin/sh unregistered -c 'spire-agent api fetch x509 -socketPath ${agentSocket} -write /tmp/deploytest'")[0] == 0
      ))
      _, login_res = https_api(
          siteB,
          "POST",
          "https://control:8200/v1/auth/cert/login",
          {"name": "site-b-bao-mcp"},
          cacert="/etc/chobits/bao-ca.crt",
          cert="/tmp/deploytest/svid.0.pem",
          key="/tmp/deploytest/svid.0.key",
      )
      deploy_tok = login_res["auth"]["client_token"]
      _, wrap_resp = https_api(
          siteB,
          "GET",
          "https://control:8200/v1/secret/data/prod/deploy-token",
          headers={"X-Vault-Token": deploy_tok},
          cacert="/etc/chobits/bao-ca.crt",
      )
      wrap_tok = wrap_resp["wrap_info"]["token"]
      wrap_acc = wrap_resp["wrap_info"]["accessor"]
      https_api(
          control,
          "POST",
          f"https://localhost:8790/gate/v1/requests/{wrap_acc}/decision",
          {"action": "approve", "approver": "alice@telegram"},
          headers=gate_hdrs,
          cacert="/tmp/spire-bundle.pem",
      )
      u1_status, u1_body = https_api(
          control,
          "POST",
          "https://control:8200/v1/sys/wrapping/unwrap",
          {},
          headers={"X-Vault-Token": wrap_tok},
          cacert="/etc/chobits/bao-ca.crt",
      )
      assert u1_status == 200 and u1_body["data"]["data"]["token"] == "super-secret-prod-deploy-273", (u1_status, u1_body)
      u2_status, _ = https_api(
          control,
          "POST",
          "https://control:8200/v1/sys/wrapping/unwrap",
          {},
          headers={"X-Vault-Token": wrap_tok},
          cacert="/etc/chobits/bao-ca.crt",
          expect_ok=False,
      )
      assert u2_status == 400, f"Expected 400 on replay unwrap (openbao#4499 fix), got {u2_status}"
      print("  [ok] OpenBao 2.7.3 consumed control_group wrapping token on first unwrap (replay returned 400)")
      print("=== SPIFFE + OpenBao 2.7.3 NixOS multi-VM zero-trust suite passed! ===")
    '';
}
