//! The authenticated visual editor uses the same Lisp layout as the shop.
//! POST preview has no writes. Loading a past design produces a draft, and
//! publishing it appends a new version without changing order history.
use super::{
    Core, Json, Nav, Req, Resp, Result, clean, db, field,
    merchant::{Program, STARTER, catalog},
    pages::{self, e},
    sha256,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

const SUMMER: &str = include_str!("../../../../../../examples/amazon/summer.lisp");

struct Draft {
    store: Json,
    source: String,
}

impl Draft {
    fn read(db: &Connection, store: &Json, version: i64) -> Result<Option<Self>> {
        let mut copy = store.clone();
        Ok(db
            .query_row(
                "SELECT name,headline,theme,accent,source FROM designs WHERE store=? AND version=?",
                params![store["id"].as_i64(), version],
                |row| {
                    for (i, k) in ["name", "headline", "theme", "accent"].into_iter().enumerate() {
                        copy[k] = row.get::<_, String>(i)?.into();
                    }
                    Ok(Self { store: copy, source: row.get(4)? })
                },
            )
            .optional()?)
    }

    fn record(&self, db: &Connection, version: i64) -> Result<()> {
        let s = &self.store;
        db.execute(
            "INSERT INTO designs(store,version,name,headline,theme,accent,source,created)
                    VALUES(?,?,?,?,?,?,?,?)",
            params![
                s["id"].as_i64(),
                version,
                s["name"].as_str(),
                s["headline"].as_str(),
                s["theme"].as_str(),
                s["accent"].as_str(),
                self.source,
                db::now()
            ],
        )?;
        Ok(())
    }

    fn publish(&self, db: &mut Connection, live: &Draft, version: i64) -> Result<()> {
        let tx = db.transaction()?;
        if version == 0 {
            live.record(&tx, 0)?;
        }
        self.record(&tx, version + 1)?;
        let s = &self.store;
        tx.execute(
            "UPDATE stores SET name=?,headline=?,theme=?,accent=? WHERE id=?",
            params![
                s["name"].as_str(),
                s["headline"].as_str(),
                s["theme"].as_str(),
                s["accent"].as_str(),
                s["id"].as_i64()
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn check(&self, c: &Core) -> Result<Program> {
        let s = &self.store;
        if !c.release.program.themes.iter().any(|t| s["theme"] == *t)
            || !c.release.program.accents.iter().any(|a| s["accent"] == *a)
        {
            return Err("Choose a current layout and colour.".into());
        }
        Ok(Program::compile(&self.source)?)
    }
}

use pages::Editor;

impl Editor<'_> {
    // The retry form must work even when no rendering worker is available.
    fn unavailable(&mut self, c: &Core, nav: &Nav, draft: &Draft) -> Result<Resp> {
        eprintln!("event=request_failed step=design_preview");
        self.error = Some("Preview unavailable. Nothing was published. Retry your draft below.".into());
        let controls = self.controls(c, draft, "Preview unavailable")?;
        let form = format!(
            r#"<form method=post action=/admin/design>{controls}
            <label>Store name<input name=name required maxlength=60 value="{}"></label>
            <label>Headline<input name=headline maxlength=120 value="{}"></label></form>"#,
            e(draft.store["name"].as_str().unwrap_or_default()),
            e(draft.store["headline"].as_str().unwrap_or_default())
        );
        Ok(Resp::html(503, pages::admin(nav, "Design preview", None, &form)))
    }

    fn controls(&self, c: &Core, draft: &Draft, preview: &str) -> Result<String> {
        let store = &draft.store;
        let mut q =
            c.db.prepare("SELECT version,headline FROM designs WHERE store=? ORDER BY version DESC LIMIT 30")?;
        let history = q
            .query_map([store["id"].as_i64()], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(self.markup(store, &draft.source, &c.release.program.themes, &c.release.program.accents, &history, preview))
    }
}

pub fn page(c: &mut Core, nav: &Nav, r: &Req) -> Result<Resp> {
    if !c.release.program.design {
        return Ok(Resp::text(409, "Publish a theme that supports the visual editor first."));
    }
    let store = nav.store;
    let id = store["id"].as_i64().ok_or("missing store")?;
    let version: i64 =
        c.db.query_row("SELECT coalesce(max(version),0) FROM designs WHERE store=?", [id], |r| r.get(0))?;
    let source = Draft::read(&c.db, store, version)?.map_or_else(|| STARTER.to_owned(), |d| d.source);
    let live = Draft { store: store.clone(), source };
    let rev = sha256(&format!("{version}:{}:{store}", c.release.version));
    let mut editor = Editor {
        csrf: nav.csrf,
        revision: &rev,
        version,
        message: "Preview changes here before publishing.",
        error: None,
        sample: 10000,
        units: 1,
        testing: field(&r.form, "action") == "test",
    };
    let mut draft = Draft { store: store.clone(), source: live.source.clone() };
    let mut publish = false;
    if r.method == "POST" {
        let f = &r.form;
        if !super::forms::same_revision(f, &rev) {
            return Ok(Resp::html(
                409,
                pages::admin(
                    nav,
                    "Design changed",
                    None,
                    "<p>Another edit was saved. Go back to copy your draft or <a href=/admin/design>load the latest version</a>.</p>",
                ),
            ));
        }
        publish = match field(f, "action") {
            "publish" => true,
            "preview" | "test" => false,
            _ => return Ok(Resp::text(400, "unknown design action")),
        };
        let name = clean(field(f, "name"), 60, false).filter(|s| !s.is_empty());
        let headline = clean(field(f, "headline"), 120, false);
        let (Some(name), Some(headline)) = (name, headline) else {
            return Ok(Resp::text(
                422,
                "Enter a store name up to 60 characters and a single-line headline up to 120 characters.",
            ));
        };
        draft.store["name"] = name.into();
        draft.store["headline"] = headline.into();
        for k in ["theme", "accent"] {
            draft.store[k] = field(f, k).into();
        }
        draft.source = field(f, "source").replace("\r\n", "\n");
        editor.sample = pages::parse_dollars(field(f, "sample")).filter(|n| *n <= 99_999_900).unwrap_or(10000);
        editor.units = field(f, "units").parse::<i64>().unwrap_or(1).clamp(1, 4950);
        editor.message = "Private preview. Your customers still see the published store.";
    } else if r.query("sample") == "summer" {
        draft.source = SUMMER.to_owned();
        editor.message =
            "Sample preview only. Publish to replace your store code or return to the dashboard to discard.";
        editor.testing = true;
        editor.sample = 4000;
    } else if !r.query("restore").is_empty() {
        let Some(old) = Draft::read(&c.db, store, r.query("restore").parse().unwrap_or(-1))? else {
            return Ok(Resp::not_found());
        };
        draft = old;
        editor.message = "Earlier design loaded privately. Publish to restore it as a new version.";
    } else if r.query("m") == "published" {
        editor.message = "Published. Your store is up to date.";
    }

    let raw = json!({"products":db::products(&c.db,id,true)?});
    let mut data = raw.clone();
    draft.store["release"] = c.release.version.into();
    draft.store["cart_count"] = 0.into();
    let checked = (|| -> Result<_> {
        let mut program = draft.check(c)?;
        catalog(Some(&mut program), &draft.store, &mut data)?;
        Ok(program.offer(editor.sample, editor.units)?)
    })();
    let preview = match checked {
        Ok(offer) => {
            if let Some(worker) = c.release.renderer.as_mut() {
                let request = serde_json::to_string(&(
                    "merchant/preview",
                    (&draft.source, &draft.store, &raw, editor.sample, editor.units),
                ))?;
                if worker.verify(&request, &json!([data, offer.percent, offer.free_shipping])).is_err() {
                    return editor.unavailable(c, nav, &draft);
                }
            }
            // A failed customer render must never publish the draft.
            draft.store["banner_html"] = data["banner_html"].clone();
            if c.render_page("home", &draft.store, &data).is_err() {
                return editor.unavailable(c, nav, &draft);
            }
            if publish {
                draft.publish(&mut c.db, &live, version)?;
                c.programs.invalidate(id);
                return Ok(Resp::redirect("/admin/design?m=published"));
            }
            let shipping = if offer.free_shipping { 0 } else { db::shipping_for(&draft.store, editor.sample) };
            format!("{}% off · {} shipping", offer.percent, pages::money(shipping))
        }
        Err(err) => {
            editor.error = Some(err.to_string());
            data = raw;
            catalog(None, &draft.store, &mut data)?;
            draft.store["theme"] = store["theme"].clone();
            draft.store["accent"] = store["accent"].clone();
            "Fix the error above and preview again.".to_owned()
        }
    };
    draft.store["banner_html"] = data["banner_html"].clone();
    draft.store["controls"] = editor.controls(c, &draft, &preview)?.into();
    let Ok(html) = c.render_page("home", &draft.store, &data) else {
        return editor.unavailable(c, nav, &draft);
    };
    Ok(Resp::html(if editor.error.is_some() { 422 } else { 200 }, html))
}
