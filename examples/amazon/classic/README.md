# April 2000 storefront

Start [Bazaar](../README.md#run-locally) and visit [/classic](http://127.0.0.1:8080/classic).
Search for `Hearts`, open the book, add it to the cart, change its quantity,
and place a mock order. Your Account lists the ten latest receipts in this
browser. The fictional Alex profile changes the greeting. It has no login or
payment credentials. Bids, ratings, and greeting cards are private simulations.

## What the archive establishes

The [April 7 reference](https://gameguru.ru/clf/0c/71/a4/e0/news.1_ysjrq3znwkh3qzsjdwamaa.png)
is 2016 × 1450 pixels. The desktop layout uses 1008 × 725 logical pixels
at 2×. [Version Museum](https://www.versionmuseum.com/history-of/amazon-website)
documents the [1999 store](https://www.versionmuseum.com/images/websites/amazon-website/amazon-website%5E1999%5Ehomepage.png),
[another 2000 homepage](https://www.versionmuseum.com/images/websites/amazon-website/amazon-website%5E2000%5Ehomepage.png)
and the [Hearts in Atlantis page](https://www.versionmuseum.com/images/websites/amazon-website/amazon-website%5E2000%5Eproduct-page.png).

The two PNGs preserve the homepage and book references. CSS selects individual
graphics such as the period tab artwork, campaign, logo and icons.
Links, search, columns, copy, listings, forms and totals are HTML. The demo
disclosure, content below the reference, other product artwork, mobile layouts,
search, cart and checkout are reconstructions. Catalog entries are sample data.
Keep these historical assets in the private demo. This is unaffiliated with Amazon.

## Runtime

`store.lisp` renders pages in the live `classic` namespace. The host binds the
HTML fragments before compiling the merchant release. An operator can append
`(ns classic)` and a replacement definition to the current release and publish
it through the existing local control socket. Rolling back restores the previous
definitions. Changes to the bundled defaults, assets and catalog require a rebuild.

The Rust host owns pricing in integer cents and keeps the demo state in
`classic_sessions` apart from merchant orders and payments. The cookie is a
random bearer token. Only its digest is stored. Sessions expire after 90 days
without changes. Each mutation advances a revision, so stale checkout forms
cannot create a second order.

## Verification

From the repository root, run the integration test and exercise a disposable
local instance with Chrome and `playwright-core` available to Node.

```sh
cargo test --locked --test commerce classic
node scripts/classic-browser.cjs http://127.0.0.1:8080
```

The browser test checks desktop positions, homepage destinations, catalog
details, bidding, ratings, wish lists, checkout, receipt history and narrow
layouts. Screenshots go to `target/classic`. The integration test covers
live publication and rollback, restart, cross-origin rejection, duplicate
confirmation, server-side totals, receipt isolation and merchant order counts.

## Catalog photos

Each product has a [documented reference image](IMAGES.md) in `photos/<id>.jpg`.
The catalog, search, product, wish list, cart, checkout and receipt use those
same files, embedded at compile time. The Rust tests check catalog coverage.
The Chrome test also decodes every product photo on the listing and detail pages.
A new image requires a rebuild. No third-party image requests run in the shop.

Run `python3 scripts/classic-photos.py` from the repository root to stage
330-pixel thumbnails under `target/classic/photos/`. The importer calls
[Wikimedia Commons imageinfo](https://www.mediawiki.org/wiki/API:Imageinfo)
with reviewed file titles and verifies the CC0 label and JPEG format.
Compare with the product before copying a photo into `photos/` and recording its source.

- [Canon S10](https://commons.wikimedia.org/wiki/File:Canon_S10.jpg) by 1e-Skip, CC0.
- [Sony Discman](https://commons.wikimedia.org/wiki/File:Jaren_80_%E2%80%93_2009-046-272_(9624488774).jpg) by Studio Alijn, CC0. The catalog describes a representative portable player.

For books, [Open Library Covers](https://openlibrary.org/dev/docs/api/covers)
accepts an ISBN. For music, [Cover Art Archive](https://musicbrainz.org/doc/Cover_Art_Archive/API)
accepts a MusicBrainz release or release-group ID. These are separate lookup
options. Neither is called by the store or the Commons importer.
