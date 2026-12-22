"""MkDocs hooks for the MCLE site.

The guides live in docs/, but the landing page, status, changelog, design and contributing
pages are repository-root files. They are added as generated pages, and links that leave
docs/ are pointed at those pages or at the file on GitHub.
"""

import posixpath
import re
from pathlib import Path

from mkdocs.structure.files import File

ROOT = Path(__file__).resolve().parent.parent
REPO = "https://github.com/sangmeshcp/MCLE"
PAGES = {
    "README.md": "index.md",
    "STATUS.md": "reference/status.md",
    "CHANGELOG.md": "reference/changelog.md",
    "DESIGN.md": "reference/design.md",
    "CONTRIBUTING.md": "reference/contributing.md",
}
# Generated files served as they are.
ASSETS = ("llms.txt", "coverage/coverage.json")
LINK = re.compile(r"(\]\(|\]: )(?!https?:|mailto:|#)([^)\s#]+)(#[^)\s]*)?")
ALERT = re.compile(r"^> \[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\]\n((?:>.*\n?)*)", re.M)


def _target(repo_path, page_uri):
    """The link for repository path `repo_path`, written from the site page `page_uri`."""
    if repo_path in PAGES:
        dest = PAGES[repo_path]
    elif repo_path in ASSETS:
        dest = repo_path
    elif repo_path.startswith("docs/") and repo_path.endswith(".md"):
        dest = repo_path[len("docs/"):]
        if dest == "README.md":
            return None
    else:
        kind = "tree" if (ROOT / repo_path).is_dir() else "blob"
        return f"{REPO}/{kind}/main/{repo_path}"
    return posixpath.relpath(dest, posixpath.dirname(page_uri) or ".")


def _rewrite(markdown, source_repo_path, page_uri):
    base = posixpath.dirname(source_repo_path)

    def sub(m):
        prefix, path, anchor = m.group(1), m.group(2), m.group(3) or ""
        repo_path = posixpath.normpath(posixpath.join(base, path))
        if repo_path.startswith("docs/") and not repo_path.endswith("README.md") and source_repo_path.startswith("docs/"):
            return m.group(0)
        if repo_path == "docs/README.md" or repo_path == "docs":
            return f"{prefix}{posixpath.relpath('index.md', posixpath.dirname(page_uri) or '.')}{anchor}"
        if repo_path == "docs/decisions/README.md" and source_repo_path.startswith("docs/"):
            return m.group(0)
        target = _target(repo_path, page_uri)
        return f"{prefix}{target}{anchor}" if target else m.group(0)

    markdown = LINK.sub(sub, markdown)

    def alert(m):
        body = re.sub(r"^> ?", "    ", m.group(2), flags=re.M)
        return f"!!! {m.group(1).lower()}\n{body}"

    return ALERT.sub(alert, markdown)


def on_files(files, config):
    for src, uri in PAGES.items():
        text = (ROOT / src).read_text(encoding="utf-8")
        if src == "README.md":
            text = re.sub(r'<div align="center">|</div>', "", text)
        files.append(File.generated(config, uri, content=text))
    for path in ASSETS:
        files.append(File.generated(config, path, content=(ROOT / path).read_text(encoding="utf-8")))
    return files


def on_page_markdown(markdown, page, config, files):
    uri = page.file.src_uri
    source = {v: k for k, v in PAGES.items()}.get(uri, f"docs/{uri}")
    return _rewrite(markdown, source, uri)
