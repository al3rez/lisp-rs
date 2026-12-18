"""Fetch reviewed CC0 JPEGs from Wikimedia Commons into a staging directory."""

import json
from pathlib import Path
from urllib.parse import urlencode, urlsplit
from urllib.request import Request, urlopen

# Match by reviewed file title. Search results can include unrelated products.
PHOTOS = {
    "camera": "File:Canon S10.jpg",
    "disc": "File:Jaren 80 – 2009-046-272 (9624488774).jpg",
}
OUT = Path(__file__).resolve().parents[1] / "target/classic/photos"


def fetch(url, mime):
    req = Request(url, headers={"User-Agent": "BazaarPrivateDemo/0.1 (product photo import)"})
    with urlopen(req, timeout=20) as response:
        if response.headers.get_content_type() != mime:
            raise ValueError(f"Unexpected response type for {url}")
        data = response.read(2_000_001)
        if len(data) > 2_000_000:
            raise ValueError(f"Oversize response for {url}")
        return data


def main():
    params = urlencode({
        "action": "query", "format": "json", "formatversion": 2,
        "titles": "|".join(PHOTOS.values()), "prop": "imageinfo",
        "iiprop": "url|extmetadata", "iiurlwidth": 330,
    })
    result = json.loads(fetch("https://commons.wikimedia.org/w/api.php?" + params, "application/json"))
    pages = {p["title"]: p for p in result["query"]["pages"]}
    OUT.mkdir(parents=True, exist_ok=True)
    for sku, title in PHOTOS.items():
        info = pages[title]["imageinfo"][0]
        if info["extmetadata"]["LicenseShortName"]["value"] != "CC0":
            raise ValueError(f"Check the new license for {title}")
        url = info["thumburl"]
        parsed = urlsplit(url)
        if parsed.scheme != "https" or parsed.hostname not in {"upload.wikimedia.org", "thumb.wikimedia.org"}:
            raise ValueError(f"Unexpected thumbnail location for {title}")
        photo = fetch(url, "image/jpeg")
        if not photo.startswith(b"\xff\xd8\xff"):
            raise ValueError(f"Missing JPEG signature for {title}")
        path = OUT / f"{sku}.jpg"
        path.write_bytes(photo)
        print(path, info["descriptionurl"])


if __name__ == "__main__":
    main()
