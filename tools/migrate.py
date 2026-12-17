"""Opt-in migration of the macOS Voxa defaults domain. No network or UI."""

import datetime
import fcntl
import hashlib
import math
import os
from pathlib import Path
import plistlib
import stat
import subprocess
import sys
import tempfile


class MigrationError(Exception):
    """Only static, non-sensitive messages may reach the command line."""


def require(condition, message="Invalid legacy data. No records were imported."):
    if not condition:
        raise MigrationError(message)


def encode(value):
    return plistlib.dumps(value, fmt=plistlib.FMT_BINARY, sort_keys=True)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def convert(defaults, root, now):
    """Validate before publishing anything. Keep unknown settings losslessly."""
    # defaults export can successfully return an empty dictionary for a
    # missing domain. Do not mark a fresh profile as migrated in that case.
    require(isinstance(defaults, dict) and defaults, "No legacy preferences to migrate.")
    settings = defaults.copy()
    history = settings.pop("history", [])
    require(isinstance(history, list))
    limit = settings.get("historyLimit", 50)
    days = settings.get("historyDays", 0)
    require(type(limit) is int and limit in (10, 50, 100, 250))
    require(type(days) is int and days in (0, 1, 7, 30, 90))
    for key in ("saveHistory", "saveRaw", "modelDisabled"):
        require(key not in settings or type(settings[key]) is bool)

    selected = settings.pop("speechModel", 0)
    require(type(selected) is int and selected in (0, 1, 2, 4))
    models = {"speechModel": selected, "directory": str(root / "models")}
    if "customGGUF" in settings:
        path = settings.pop("customGGUF")
        require(isinstance(path, str) and os.path.isabs(path) and "\0" not in path)
        models["customGGUF"] = path
    require(selected != 4 or "customGGUF" in models)

    # The legacy array is newest first. Disabling history stops new saves
    # without deleting previous entries. Preserve the same age/count policy.
    cutoff = now - datetime.timedelta(days=days)
    kept = []
    for item in history:
        require(isinstance(item, dict) and isinstance(item.get("text"), str))
        require(isinstance(item.get("date"), datetime.datetime))
        for key in ("raw", "model", "language"):
            require(key not in item or isinstance(item[key], str))
        for key in ("seconds", "decode", "cleanup"):
            if key in item:
                value = item[key]
                # Live meeting notes have no separate post-recording decode
                # duration. meetings_ui.h encodes this as -1 on file entries.
                live = key == "decode" and item.get("file") is True and value == -1
                require(type(value) in (float, int) and math.isfinite(value)
                        and (live or value >= 0))
        require("file" not in item or type(item["file"]) is bool)
        if len(kept) < limit and (not days or item["date"] >= cutoff):
            kept.append(item)
    return {
        "settings": encode({"version": 1, "settings": settings}),
        "models": encode({"version": 1, "models": models}),
        "history": encode({"version": 1, "entries": kept}),
    }


def private_directory(path):
    path.mkdir(mode=0o700, exist_ok=True)
    info = path.lstat()
    require(stat.S_ISDIR(info.st_mode) and info.st_uid == os.getuid()
            and not info.st_mode & 0o077, "A private migration directory is required.")


def read(path):
    try:
        info = path.lstat()
    except FileNotFoundError:
        return None
    require(stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid()
            and not info.st_mode & 0o077, "Refusing an unsafe migration file.")
    return path.read_bytes()


def publish(path, data, replace=False):
    # Same-directory staging. Link publishes atomically without clobbering
    # an existing file. Only the journal may be replaced under the lock.
    with tempfile.NamedTemporaryFile(dir=path.parent, prefix=".voxa-", delete=False) as temp:
        stage = Path(temp.name)
        try:
            temp.write(data)
            temp.flush()
            os.fsync(temp.fileno())
            if replace:
                os.replace(stage, path)
            else:
                os.link(stage, path)
        finally:
            stage.unlink(missing_ok=True)


def migrate(root, source=None, *, rollback=False):
    """Use an injected Voxa support directory and a callable returning plist bytes."""
    require(root.is_absolute(), "An absolute storage root is required.")
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    require(stat.S_ISDIR(root.lstat().st_mode), "Refusing a redirected storage root.")
    settings, history = root / "settings", root / "history"
    private_directory(settings)
    private_directory(history)
    lock = os.open(settings, os.O_RDONLY | os.O_DIRECTORY)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return transaction(root, source, rollback)
    finally:
        os.close(lock)


def transaction(root, source, rollback):
    journal = root / "settings/migration.plist"
    targets = {
        "settings": root / "settings/preferences-v1.plist",
        "models": root / "settings/models-v1.plist",
        "history": root / "history/entries-v1.plist",
    }
    raw = read(journal)
    existing = {key: read(path) for key, path in targets.items()}
    if raw is None:
        require(all(data is None for data in existing.values()),
                "Unmanaged destination files exist. Nothing was replaced.")
        if rollback:
            return "Nothing to roll back."
        data = source()
        defaults = plistlib.loads(data)
        now = datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None)
        outputs = convert(defaults, root, now)
        state = {"version": 1, "phase": "pending", "backup": digest(data),
                 "started": now, "hashes": {k: digest(v) for k, v in outputs.items()}}
        backup = root / "history" / ("legacy-" + state["backup"] + ".plist")
        saved = read(backup)
        if saved is None:
            publish(backup, data)
        else:
            require(saved == data, "Existing backup failed validation.")
        require(read(backup) == data, "Backup verification failed.")
        publish(journal, encode(state))
    else:
        state = plistlib.loads(raw)
        require(isinstance(state, dict)
                and set(state) == {"version", "phase", "backup", "started", "hashes"}
                and type(state["version"]) is int and state["version"] == 1
                and state["phase"] in ("pending", "committed", "rollback")
                and isinstance(state["started"], datetime.datetime),
                "Invalid migration journal or unsupported version.")
        fingerprint = state["backup"]
        require(isinstance(fingerprint, str) and len(fingerprint) == 64
                and all(c in "0123456789abcdef" for c in fingerprint),
                "Invalid backup identifier.")
        backup = root / "history" / ("legacy-" + fingerprint + ".plist")
        data = read(backup)
        require(data and digest(data) == fingerprint, "Missing or damaged migration backup.")
        defaults = plistlib.loads(data)
        outputs = convert(defaults, root, state["started"])
        require(state["hashes"] == {k: digest(v) for k, v in outputs.items()},
                "Migration metadata failed verification.")
        for key, content in existing.items():
            require(content == outputs[key] or (content is None and state["phase"] != "committed"),
                    "Destination changed. Refusing to overwrite or remove newer data.")

    if rollback:
        state["phase"] = "rollback"
        publish(journal, encode(state), replace=True)
        for key, path in targets.items():
            # Never remove an unrelated file that appeared since preflight.
            require(read(path) == existing[key], "Destination changed during rollback.")
            if existing[key] is not None:
                path.unlink()
        journal.unlink()
        return "Migration rolled back. Original preferences and backup retained."

    require(state["phase"] != "rollback", "Finish the interrupted rollback first.")
    if raw is not None:
        require(encode(plistlib.loads(source())) == encode(defaults),
                "Legacy preferences changed. Review before rolling back and importing again.")
    if state["phase"] == "committed":
        return "Already migrated."
    for key, path in targets.items():
        if existing[key] is None:
            publish(path, outputs[key])
    # A pending journal is safe to resume. Never publish it as committed
    # if a target changed during the transaction.
    require(all(read(path) == outputs[key] for key, path in targets.items()),
            "Migration output verification failed.")
    state["phase"] = "committed"
    publish(journal, encode(state), replace=True)
    return "Migration complete."


def export_defaults():
    return subprocess.run(
        ["/usr/bin/defaults", "export", "sh.codework.voxa", "-"],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=30, check=True,
    ).stdout


def main():
    if sys.platform != "darwin" or sys.argv[1:] not in (["migrate"], ["rollback"]):
        sys.exit("On macOS, run python3 tools/migrate.py migrate or rollback.")
    try:
        root = Path.home() / "Library/Application Support/Voxa"
        print(migrate(root, export_defaults, rollback=sys.argv[1] == "rollback"))
    except MigrationError as error:
        sys.exit(str(error))
    except Exception:
        # OS and plist errors can contain filenames or private record contents.
        sys.exit("Migration failed. Check permissions, disk space and data integrity.")


if __name__ == "__main__":
    main()
