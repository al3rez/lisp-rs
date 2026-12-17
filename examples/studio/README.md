# Fieldwork Press

A private, single-owner demonstration of a browser store builder. Open the
store in one tab and **Edit store** in another. Change a price or headline,
save it and refresh the first tab. Under **Live layout**, choose Journal
and publish. Reloading the store shows the same catalog with a new rendering
function and a new Lisp macro. Switching back to Gallery is another checked
publication. No checkout, real purchases or payment credentials are involved.

The [store](store.lisp) owns the catalog, validation, update conflicts and
HTML generation. [Gallery](gallery.lisp) and [Journal](journal.lisp) supply
different compiled definitions of `card` and `collection`. [pack.py](pack.py)
embeds the six original vector illustrations, editor and stylesheet in each
release. Rebuild the CSS after changing style.css with Tailwind CLI 4.3.3
from this directory.

```sh
tailwindcss -i style.css -o store.css --minify
```

## Access boundary

The opt-in `tailnet` command is for a trusted, single-user machine running
[Tailscale Serve](https://tailscale.com/docs/features/tailscale-serve#identity-headers).
Serve terminates HTTPS and supplies the identity. The loopback listener checks
the exact host, forwarded protocol and login on every request. It also requires
a matching HTTPS Origin and JSON for writes. Use an untagged device signed in
as the configured owner. Other identities, including anonymous or tagged
clients, cannot open the shop.

**Local processes are trusted.** Software on the host can forge loopback
headers. Never expose the backend port directly, use Funnel or proxy it through
a server that passes user-supplied identity headers. Use a private host. The
ordinary `app` command retains its separate bearer-token policy.

The owner can POST catalog and store changes to `/edit`. A POST to
`/_image/<template>` accepts only an expected release number. It resolves the
name against files loaded by the operator at startup. The server validates and
publishes the corresponding source on the image queue. Arbitrary source and
file paths are never accepted from the browser. Full operator commands remain
on the private Unix socket.

## Running a separate instance

Use a free local port and an unused HTTPS port. Check `tailscale serve status`
first. From the workspace root on a trusted machine with Tailscale running,
prepare a fresh instance as the operator. The helper below uses the machine
owner's personal Tailscale login. Review the owner before using a shared host.

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release --locked
python3 scripts/studio-test.py
umask 077
dir=$(mktemp -d /tmp/print-shop.XXXXXXXX)
for template in gallery journal; do
  python3 examples/studio/pack.py "$template" > "$dir/$template.lisp"
done
python3 - "$dir" <<'PY'
import json, pathlib, subprocess, sys
info = json.loads(subprocess.check_output(["tailscale", "status", "--json"]))
node = info["Self"]
assert not node.get("Tags")
policy = dict(host=node["DNSName"].rstrip(".") + ":9444",
              login=info["User"][str(node["UserID"])]["LoginName"],
              templates=["gallery", "journal"])
(pathlib.Path(sys.argv[1]) / "tailnet.json").write_text(json.dumps(policy))
PY
target/release/lisp-rs tailnet "$dir/gallery.lisp" "$dir" 19433
```

In a second terminal, `tailscale serve --https=9444 http://127.0.0.1:19433`
starts a foreground proxy. Use the printed URL. Stop with Ctrl-C.
For persistent operation use a stable private directory and reopen with
`tailnet - DIR PORT`. Replacing a template file requires reloading the trusted
template set at startup. The live release stays in SQLite until explicitly
published. See [operations](../../OPERATIONS.md) for backup and restore.

## Mac service

The local installation uses a per-user LaunchAgent named
`local.lisp-rs.print-shop` and a copy of the binary in
`~/.local/share/lisp-rs`. The private `print-shop` subdirectory holds the
database, owner policy, template files, token and control socket. Launchd
starts it at login and restarts it on exit. Availability depends on the Mac,
the login session and its Tailscale connection. The HTTPS port is 9443 and the
loopback backend is 19432. Neither credentials nor instance data belong in git.

```sh
root="$HOME/.local/share/lisp-rs"
"$root/lisp-rs" probe "$root/print-shop"
"$root/lisp-rs" status "$root/print-shop"
launchctl print "gui/$(id -u)/local.lisp-rs.print-shop"
tailscale serve status
```

To withdraw just this installation, verify the port mapping first. Use
`tailscale serve --https=9443 off` and
`launchctl bootout "gui/$(id -u)/local.lisp-rs.print-shop"`.
Disable the LaunchAgent before the next login if retiring it permanently.
Do not reset Tailscale Serve because other services may share the machine.
