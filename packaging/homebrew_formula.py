"""Generate the stable Homebrew formula from the native release downloads."""

import argparse
import hashlib
import re
import tarfile
import zipfile
from pathlib import Path
from string import Template

PRODUCT = "synthesis-calendar-sync"
RELEASES = (
    "https://github.com/synthesisengineering/synthesis-calendar-sync/releases/download"
)
ARCHIVES = {
    "mac_arm": "aarch64-apple-darwin.zip",
    "mac_intel": "x86_64-apple-darwin.zip",
    "linux_arm": "aarch64-unknown-linux-gnu.tar.gz",
    "linux_intel": "x86_64-unknown-linux-gnu.tar.gz",
}

FORMULA = Template("""class SynthesisCalendarSync < Formula
  desc "Keep availability in sync across your calendars"
  homepage "https://synthesiswork.org/calendar-sync/"
  version "$version"
  license "Apache-2.0"$revision

  on_macos do
    on_arm do
      url "$mac_arm_url", using: :nounzip
      sha256 "$mac_arm_sha"
    end
    on_intel do
      url "$mac_intel_url", using: :nounzip
      sha256 "$mac_intel_sha"
    end

    depends_on macos: :ventura
  end

  on_linux do
    on_arm do
      url "$linux_arm_url"
      sha256 "$linux_arm_sha"
    end
    on_intel do
      url "$linux_intel_url"
      sha256 "$linux_intel_sha"
    end

    depends_on "dbus"
    depends_on "libx11"
    depends_on "libxcursor"
    depends_on "libxi"
    depends_on "libxkbcommon"
    depends_on "mesa"
    depends_on "wayland"
  end

  def install
    cli = "synthesis-calendar-sync"
    gui = "#{cli}-desktop"
    if OS.mac?
      app = "Synthesis Calendar Sync.app"
      system "/usr/bin/ditto", "-x", "-k", Dir["*.zip"].fetch(0), "unpacked"
      prefix.install buildpath/"unpacked"/app
      bin.install_symlink [prefix/app/"Contents/MacOS"/cli, prefix/app/"Contents/MacOS"/gui]
    else
      bin.install "bin/#{cli}", "bin/#{gui}"
      (share/"applications").install "calendar-sync.desktop" => "org.synthesiswork.CalendarSync.desktop"
      (share/"icons/hicolor/256x256/apps").install "calendar-sync.png" => "org.synthesiswork.CalendarSync.png"
    end
  end

  def caveats
    "Open the app with synthesis-calendar-sync-desktop. Run synthesis-calendar-sync demo for a sample schedule."
  end

  test do
    output = shell_output("#{bin}/synthesis-calendar-sync --json --data-dir '#{testpath}/sample' demo")
    titles = JSON.parse(output).fetch("rows").map { |row| row.fetch("title") }
    assert_includes titles, "Family commitment — please ask before booking"
    assert_includes titles, "Focus time — may book over"
    assert_predicate bin/"synthesis-calendar-sync-desktop", :executable?
    if OS.mac?
      system "/usr/bin/codesign", "--verify", "--deep", "--strict", prefix/"Synthesis Calendar Sync.app"
    else
      assert_predicate share/"applications/org.synthesiswork.CalendarSync.desktop", :file?
      assert_predicate share/"icons/hicolor/256x256/apps/org.synthesiswork.CalendarSync.png", :file?
    end
  end
end
""")


def release_hashes(manifest):
    hashes = {}
    for line in manifest.read_text(encoding="utf-8").splitlines():
        match = re.fullmatch(r"([a-f0-9]{64}) [ *]([a-zA-Z0-9][a-zA-Z0-9.+_-]*)", line)
        if not match:
            raise ValueError(f"Invalid SHA-256 manifest entry in {manifest.name}")
        digest, filename = match.groups()
        if filename in hashes:
            raise ValueError(f"Duplicate SHA-256 entry for {filename}")
        hashes[filename] = digest
    return hashes


def check_payload(path):
    if path.suffix == ".zip":
        contents = "Synthesis Calendar Sync.app/Contents/"
        required = {
            contents + "Info.plist",
            contents + "MacOS/" + PRODUCT,
            contents + "MacOS/" + PRODUCT + "-desktop",
        }
        with zipfile.ZipFile(path) as archive:
            files = {
                entry.filename for entry in archive.infolist() if not entry.is_dir()
            }
    else:
        root = path.name.removesuffix(".tar.gz") + "/"
        required = {
            root + name
            for name in (
                "bin/" + PRODUCT,
                "bin/" + PRODUCT + "-desktop",
                "calendar-sync.desktop",
                "calendar-sync.png",
            )
        }
        with tarfile.open(path, mode="r:gz") as archive:
            files = {entry.name for entry in archive if entry.isfile()}
    missing = required - files
    if missing:
        raise ValueError(f"{path.name} is missing {', '.join(sorted(missing))}")


def generate(version, downloads):
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", version):
        raise ValueError("Use the stable version from the release tag, such as 0.1.0")
    hashes = release_hashes(downloads / "SHA256SUMS")
    # The source-built tap preview already used 0.1.0 at revision zero.
    values = {
        "version": version,
        "revision": "\n  revision 1" if version == "0.1.0" else "",
    }
    for platform, suffix in ARCHIVES.items():
        filename = f"{PRODUCT}-{version}-{suffix}"
        if filename not in hashes:
            raise ValueError(f"SHA256SUMS is missing {filename}")
        path = downloads / filename
        with path.open("rb") as handle:
            actual = hashlib.file_digest(handle, "sha256").hexdigest()
        if actual != hashes[filename]:
            raise ValueError(f"SHA-256 mismatch for {filename}")
        check_payload(path)
        values[f"{platform}_url"] = f"{RELEASES}/v{version}/{filename}"
        values[f"{platform}_sha"] = actual
    return FORMULA.substitute(values)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True)
    parser.add_argument(
        "--downloads",
        required=True,
        type=Path,
        help="Folder with SHA256SUMS and the four portable archives",
    )
    args = parser.parse_args()
    try:
        formula = generate(args.version, args.downloads)
        (args.downloads / f"{PRODUCT}.rb").write_text(
            formula, encoding="utf-8", newline="\n"
        )
    except (OSError, ValueError, tarfile.TarError, zipfile.BadZipFile) as error:
        parser.exit(1, f"{parser.prog}: {error}\n")


if __name__ == "__main__":
    main()
