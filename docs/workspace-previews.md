# Workspace previews

Use **Preview** below **Editor** in a thread's right rail. Pick a plugin, review
its inputs and select **Start preview**. The plus button opens another launcher.
Switching threads, projects or sidebar tabs preserves open previews. The
sidebar also keeps them when it folds automatically on a narrow screen.

Each Studio page can have three previews open across all threads. To start
or reconnect a fourth, select a preview to stop first. Cancel to keep all
three. If the selected service fails to stop, Studio won't start the new one.

**Stop preview** ends one service. Closing the sidebar manually asks you
to stop all previews open in that thread on this page, including hidden
ones. Save your work before confirming. Stopping a service also disconnects
separate windows using it. Closing the browser tab or losing the connection
leaves cleanup to the server's idle timeout.

**Remember inputs on this browser** is optional. Studio keeps up to 30 entries in
local storage per site, user ID and workspace ID, with pinned entries first.
Select an entry to review, rename or edit it before starting. A different plugin
version requires a new launch. Secret fields and session tickets are excluded.
Never put credentials into ordinary text or command fields. The history belongs
to the browser and can be deleted there. There are no shared launch profiles.

## Try the static demo

Run `just demo-ui` from the repository root. Open `/?demo_scenario=preview` on
the printed URL or choose **Workspace previews** in the product tour. Start a
plugin with the default inputs. Use **+** to open the others. Try full screen
or a separate tab for larger drawings.

| Plugin | What to try |
| --- | --- |
| Web development | Move the bore diameter slider. The plate and its material volume update in the browser. |
| LEF/DEF Viewer | Inspect the three inverters and four nets parsed from the bundled LEF and DEF. Drop your own layout into the viewer to inspect it locally. |
| Offshape | Rotate the plate, inspect its faces and switch to **2D Views** for the engineering drawing. |

Studio uses the regular preview controls and plugin manifests. Its demo server
simulates admin switches and the lifetime of preview tabs. It never runs the
command, watches workspace files or rebuilds Python models. The examples load
from the same static site. They require no Chobits server, wildcard DNS or
preview gateway. Browser history is still opt-in.

The existing `just deploy-demo` target packages the same demo. To build it
without publishing, run `nix build .#chobits-studio-demo` and serve the result
with a static HTTP server. The [demo asset build](../pkgs/studio/preview-assets.nix)
uses the LEF/DEF Viewer static bundle and Offshape web bundle pinned in
`flake.lock`. Local Vite demo commands also use this build. Production Studio
does not include the viewer bundles.

The [examples](../examples/preview) include a precomputed Offshape scene so a
demo build needs no CAD toolchain. To regenerate it with Offshape installed,
run these commands from the repository root. Use a fresh workspace for the
scene revision.

```sh
work=$(mktemp -d)
offshape build "$PWD/examples/preview/models/plate.py" --workspace "$work"
python3 examples/preview/models/export.py "$work/.offshape/scene/rev_0001"
```

## Install on a site

The preview wildcard and exact workspace host share the
[workspace ingress](server-spec.md#direct-studio-requests). Keep Studio
outside the wildcard and preserve the original authority and Origin on
both routes. Aigis runs the installed plugins and reports manifests
to core.

The feature is off by default. Use a Linux site with unprivileged user and
network namespaces, Bubblewrap, Python 3 and a POSIX shell. Run Studio over
HTTPS. Choose a wildcard preview suffix under the same registrable domain as
Studio, with Studio itself outside the wildcard. For example, use
`studio.example.org` and `*.preview.example.org`. The embedded viewer relies on
same-site, host-only cookies. Configure wildcard DNS and TLS at the ingress.

Install reviewed, operator-owned plugin directories outside any workspace. The
[three adapters](../preview-plugins) ship as source with Chobits. The application
dependencies are separate. For a flake deployment, use the Chobits, Offshape and
LEF/DEF viewer flakes as inputs. Pin their revisions in the deployment lockfile.

```nix
{ inputs, pkgs, ... }:
let
  system = pkgs.stdenv.hostPlatform.system;
  plugins = "${inputs.chobits}/preview-plugins";
in {
  services.chobits.aigis.ingressPort = 8790;
  services.chobits.aigis.publicOrigin = "https://studio.example.org";
  services.chobits.preview = {
    enable = true;
    studioOrigin = "https://studio.example.org";
    domain = "preview.example.org";
    plugins = [
      { directory = "${plugins}/web"; bin = "${pkgs.nodejs_24}/bin"; }
      {
        directory = "${plugins}/offshape";
        bin = "${inputs.offshape.packages.${system}.default}/bin";
      }
      {
        directory = "${plugins}/lefdef";
        assets = "${inputs.lefdef-web-viewer.packages.${system}.static}";
      }
    ];
  };
}
```

For other installations, merge this example into `site.aigis` in the
shared JSON configuration. Set `site.internal.core_listen_addr` to
`127.0.0.1:18790` to free port 8790 for workspace, as in the
[NixOS layout](configuration/README.md#choose-a-listener).
Run `aigis --check` to validate
the configuration and manifests. Starting a preview also requires working
namespace support and the tools referenced by its plugin.

```json
{
  "listen_addr": "127.0.0.1:8790",
  "public_origin": "https://studio.example.org",
  "preview": {
    "studio_origin": "https://studio.example.org",
    "domain": "preview.example.org",
    "plugins": [
      { "directory": "/opt/chobits/preview-plugins/web" },
      { "directory": "/opt/chobits/preview-plugins/offshape", "bin": "/opt/offshape/bin" },
      { "directory": "/opt/chobits/preview-plugins/lefdef", "assets": "/opt/lefdef/dist" }
    ]
  }
}
```

Each optional `bin` directory must supply usable executables inside the sandbox.
Nix store paths retain their absolute locations. Other bin directories appear
as `/tools`, so links outside that directory may break. Installed static assets
appear at `/assets`.

## Nginx and OAuth2 Proxy

Keep the current Studio virtual host and OAuth2 Proxy upstream. Keep the OAuth
cookie host-only on Studio and preserve the original browser Origin header.
Route [workspace API paths](server-spec.md#direct-studio-requests) on the
Studio host directly to workspace. Point the separate preview wildcard
virtual host at that same listener, outside OAuth.
The following example assumes Nginx runs on the site host. Terminate TLS with
the appropriate certificate on that host. Keep the preview gateway on loopback.

```nginx
# In the http block
map $http_upgrade $preview_connection {
    default upgrade;
    '' close;
}

server {
    listen 443 ssl;
    server_name *.preview.example.org;
    ssl_certificate /etc/nginx/preview/fullchain.pem;
    ssl_certificate_key /etc/nginx/preview/key.pem;

    location / {
        proxy_pass http://127.0.0.1:8790;
        proxy_set_header Host $host;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $preview_connection;
        proxy_buffering off;
        proxy_read_timeout 3600s;
    }
}
```

Allow Studio to frame and submit forms to the preview wildcard if the ingress
sets a Content Security Policy. Avoid injecting OAuth identity headers or an
`X-Frame-Options: DENY` header on the wildcard. Avoid logging request bodies,
credentials or application URLs with query strings. Only the fixed gateway
upstream is needed. Starting another preview requires no ingress change.

Restart workspace after changing installations. In Studio, a site administrator
opens **Settings → General → Preview plugins** and enables each desired plugin.
Core stores enablement by plugin ID in `site.db` and migrates existing
`<state_dir>/preview-enabled.json` settings on upgrade.
Disabling a plugin stops its running instances. A restart clears running
instances and sessions. Treat a replacement at an enabled ID as a trusted code
deployment.

## Application setup

- **Web development** runs the command in the specified workspace directory
  with `PORT=4173`. The default is for Vite. Install project dependencies in
  the workspace first. Each instance has private loopback, so the same port
  works concurrently. Configure other frameworks to listen on 127.0.0.1:4173
  and advertise the public HTTPS origin for WebSockets if necessary.
- **[Offshape](https://github.com/xinpian-tech/offshape)** launches
  `offshape serve` with a Python model and optional file watching. Leave the
  model empty to start with the default model. Its private `.offshape` state
  includes the session token. Temporary scenes and annotations there disappear
  on stop. Save any needed review notes in a thread post first. The adapter was
  tested against revision `8893331`.
- **[LEF/DEF Viewer](https://github.com/xinpian-tech/lefdef-web-viewer)** serves
  the built static bundle from `assets` in a small local HTTP process. Select
  workspace paths or enter them one per line. The picker includes large files
  and uses the workspace tree's 500-entry limit. The adapter delivers selected
  bytes to the browser's file-drop handler and optionally reloads after changes.
  You can also start without inputs and drop browser-local files. Tested with
  revision `1d91ed9`.

## Plugin API v1

An installation supplies a `plugin.json` and a Python `launch.py`. Use the
[web plugin](../preview-plugins/web) as a minimal example. Manifests declare
`apiVersion`, `id`, `name`, `version`, `description` and an array of `inputs`.
Each field has an `id`, `label`, `type` and optional `default`, `optional` and
`extensions`. Supported types are `boolean`, `string`, `command`, `directory`,
`file`, `files` and `secret`. A secret field cannot declare a default.
An optional `privateDirectory` mounts one temporary directory under the
workspace. An optional `minimumWidth` from 320 to 2560 lets desktop tools use a
wider viewport, scaled down to fit.

The runner calls `command(inputs, origin, port)` in `/workspace`. Return an
argument list for a foreground HTTP process. Use the supplied port on IPv4
loopback. The runner waits up to 45 seconds for a TCP listener. An optional
`fragment()` supplies a session-specific URL fragment after startup, without
the leading hash. Use only ASCII alphanumerics and `=-_.`. Keep credentials
out of stdout, command lines and history. Browser code from the application
runs on its preview origin. Studio generates the form from manifest data.

## Operational boundaries

Only a local authenticated human with write access to an open thread can
launch or use a preview. Instances belong to the launching human and workspace.
An instance can execute arbitrary project code and modify the entire workspace.
Coordinate changes with agents and other users of the same tree. Studio's
editor settings have no effect on a running preview.
Use trusted projects and operators. The sandbox provides a private network,
process tree and temporary home, with read-only system tools and a writable
workspace. It has no outbound network, other workspaces or site credentials
mounted by the runner. The browser can still make network requests. The
sandbox does not impose CPU, memory or disk quotas. The worker permission
settings and execution gate do not govern these human launches.

The site allows 16 running instances and eight concurrent starts. A reaper
checks every five seconds for exited processes, closed threads, lost access or
30 minutes without a gateway request. WebSocket frames alone do not refresh
that timer. Restart a stopped preview from the launcher. Cookie-dependent apps
and service workers are unsupported. The gateway strips cookies in both
directions. Use a single trusted ingress and keep Studio's session cookie
separate from project applications.
