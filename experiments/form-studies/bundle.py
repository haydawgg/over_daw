"""Rebuild the offline review ZIP, or check its contents against this checkout."""
import argparse
from html.parser import HTMLParser
from io import BytesIO
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from zipfile import BadZipFile, ZIP_DEFLATED, ZipFile, ZipInfo

HERE = Path(__file__).resolve().parent
HTML = "OverDAW-Form-Studies.html"
GUIDE = "Start-here.txt"
ARCHIVE = HERE / "OverDAW-Form-Studies.zip"


class OfflineAssets(HTMLParser):
    """Reject unbundled script, media and link references in the offline entry."""

    def handle_starttag(self, tag, attrs):
        for key, value in attrs:
            if value and (key == "src" or (tag == "link" and key == "href")):
                if not value.startswith(("data:", "#")):
                    raise ValueError(f"Unbundled {tag} asset: {value}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="verify without writing")
    args = parser.parse_args()
    with TemporaryDirectory() as directory:
        html = Path(directory) / HTML
        subprocess.run(["node", str(HERE / "pack.cjs"), str(html)], check=True,
                       stdout=subprocess.DEVNULL)
        assets = OfflineAssets()
        assets.feed(html.read_text(encoding="utf-8"))
        assets.close()
        files = {
            HTML: html.read_bytes(),
            GUIDE: (HERE / GUIDE).read_text(encoding="utf-8").encode("utf-8"),
        }
        if args.check:
            try:
                with ZipFile(ARCHIVE) as archive:
                    if sorted(archive.namelist()) == sorted(files) and all(
                        archive.read(name) == data for name, data in files.items()
                    ):
                        print("Preview ZIP matches the packed HTML and start guide.")
                        return
            except (BadZipFile, FileNotFoundError):
                pass
            raise SystemExit("Preview ZIP is missing or stale. Run bundle.py and commit the result.")

        # Build in memory first. Stable entry metadata avoids timestamps or machine
        # information changing the binary when the two source files haven't changed.
        output = BytesIO()
        with ZipFile(output, "w") as archive:
            for name, data in files.items():
                entry = ZipInfo(name, (1980, 1, 1, 0, 0, 0))
                entry.create_system = 3
                entry.external_attr = 0o100644 << 16
                entry.compress_type = ZIP_DEFLATED
                archive.writestr(entry, data)
        ARCHIVE.write_bytes(output.getvalue())
        print(ARCHIVE)


if __name__ == "__main__":
    main()
