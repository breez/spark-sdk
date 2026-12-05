import importlib
import os
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", ".."))
SCRIPTS = os.path.join(ROOT, ".github", "scripts")


def load(name):
    """Import one of the workflow scripts."""
    sys.path.insert(0, SCRIPTS)
    return importlib.import_module(name)


FINDING = "**Should-fix: A title**\n\nbody"
FIXED = "Fixed. <!-- breez-fix status=fixed sha=" + "a" * 40 + " -->"
FIX_SKIPPED = "Skipped: why. <!-- breez-fix status=skipped -->"
FIX_FAILED = "Not pushed. <!-- breez-fix status=failed -->"
VERIFIED = "Verified: ok. <!-- breez-verify verdict=verified -->"
NOT_VERIFIED = "Not verified: why. <!-- breez-verify verdict=not_verified -->"
CANNOT = "Needs a person to check: why. <!-- breez-verify verdict=cannot_verify -->"


def comment(body, login="github-actions", bot=True, assoc="NONE", at="2026-01-02T00:00:00Z", id=1):
    """A review comment in the shape of review_threads.THREADS."""
    return {"databaseId": id, "body": body, "url": f"https://example.test/c/{id}",
            "authorAssociation": assoc, "createdAt": at,
            "author": {"login": login, "__typename": "Bot" if bot else "User"}}


def thread(*comments, resolved=False, path="a.rs", line=7):
    """A review thread in the shape of review_threads.THREADS."""
    return {"id": "T1", "isResolved": resolved, "isOutdated": False, "path": path, "line": line,
            "subjectType": "LINE", "comments": {"nodes": list(comments)}}
