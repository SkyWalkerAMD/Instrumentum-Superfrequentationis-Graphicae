"""Print a v2 manifest for the installed isg-labpsu service account."""

import json
import pwd


def grant(channel, metric, unit, maximum):
    return {
        "id": channel + "." + metric,
        "device": "lab-psu",
        "channel": channel,
        "metric": metric,
        "unit": unit,
        "min_period_ms": 100,
        "ttl_ms": 1000,
        "min_value": 0,
        "max_value": maximum,
    }


account = pwd.getpwnam("isg-labpsu")
sources = []
for connector in ("c1", "c2"):
    for pin in range(1, 7):
        sources.append(grant("{}.pin{}".format(connector, pin), "current", "A", 65.535))
    sources.append(grant(connector, "software_alarm", "bool", 1))
    sources.append(grant(connector, "firmware_alarm", "bool", 1))

manifest = {
    "executable": "/usr/libexec/isg/plugins/isgctl",
    "gid": account.pw_gid,
    "protocol_version": 2,
    "auto_start": False,
    "binding": {
        "provider": "labpsu",
        "uid": account.pw_uid,
        "roles": ["telemetry"],
        "sources": sources,
    },
}
print(json.dumps(manifest, indent=2))
