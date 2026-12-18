//! Store-local catalog navigation. Filter before pagination and serialize
//! only known query fields into links, including the return from a save.
use super::{Json, Req};
use serde_json::json;
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Saved(BTreeSet<i64>);
impl Saved {
    pub fn read(raw: Option<&String>) -> Self {
        Self(
            raw.into_iter()
                .flat_map(|s| s.split('.'))
                .filter_map(|s| s.parse::<i64>().ok())
                .filter(|i| *i > 0)
                .take(100)
                .collect(),
        )
    }

    pub fn mark(&self, p: &mut Json) {
        p["saved"] = self
            .0
            .contains(&p["id"].as_i64().unwrap_or_default())
            .into();
    }

    pub fn update(&mut self, id: i64, save: bool) -> Option<String> {
        if save {
            if self.0.len() >= 100 && !self.0.contains(&id) {
                return None;
            }
            self.0.insert(id);
        } else {
            self.0.remove(&id);
        }
        Some(
            self.0
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join("."),
        )
    }
}

// Photography belongs to the six demo handles. New listings retain the
// merchant's selected artwork, including identically named items elsewhere.
fn category(handle: &str) -> &'static str {
    match handle {
        "speckled-mug" | "serving-bowl" | "tile-coasters" => "tableware",
        "bud-vase" | "arch-planter" => "decor",
        "linen-napkins" => "linens",
        _ => "other",
    }
}

pub(super) struct Browse {
    term: String,
    group: &'static str,
    order: &'static str,
    saved: bool,
    page: usize,
    studio: bool,
}

impl Browse {
    pub fn read(req: &Req, slug: &str) -> Self {
        let studio = slug == "fieldwork";
        Self {
            term: req.query("q").trim().chars().take(80).collect(),
            group: match req.query("category") {
                "tableware" if studio => "tableware",
                "decor" if studio => "decor",
                "linens" if studio => "linens",
                "available" => "available",
                _ => "",
            },
            order: match req.query("sort") {
                "low" => "low",
                "high" => "high",
                "new" => "new",
                _ => "",
            },
            saved: req.query("view") == "saved",
            page: req
                .query("page")
                .parse::<usize>()
                .unwrap_or(1)
                .clamp(1, 200),
            studio,
        }
    }

    fn query(&self, group: &str, order: &str) -> String {
        let mut s = form_urlencoded::Serializer::new(String::new());
        for (k, v) in [
            ("q", self.term.as_str()),
            ("category", group),
            ("sort", order),
            ("view", if self.saved { "saved" } else { "" }),
        ] {
            if !v.is_empty() {
                s.append_pair(k, v);
            }
        }
        s.finish()
    }

    pub fn suffix(&self) -> String {
        let q = self.query(self.group, self.order);
        if self.page == 1 && q.is_empty() {
            return String::new();
        }
        format!(
            "?{q}{}page={}",
            if q.is_empty() { "" } else { "&" },
            self.page
        )
    }

    pub fn data(&self, mut products: Vec<Json>, saved: &Saved) -> Json {
        let term = self.term.to_lowercase();
        products.retain_mut(|p| {
            saved.mark(p);
            if self.saved && p["saved"] != true {
                return false;
            }
            let handle = p["handle"].as_str().unwrap_or("");
            let matches = match self.group {
                "" => true,
                "available" => p["available"] == true,
                other => category(handle) == other,
            };
            matches
                && (term.is_empty()
                    || ["title", "description"].iter().any(|key| {
                        p[*key]
                            .as_str()
                            .is_some_and(|s| s.to_lowercase().contains(&term))
                    }))
        });
        let price = |p: &Json| p["price_from"].as_i64().unwrap_or(0);
        match self.order {
            "low" => products.sort_by_key(price),
            "high" => products.sort_by_key(|p| std::cmp::Reverse(price(p))),
            _ => (), // Already newest first. The default gives featured items priority.
        }
        let link = |label: &str, group: &str, sort: &str| {
            json!({
                "label":label,"href":format!("?{}#collection",self.query(group,sort)),
                "selected":group==self.group && sort==self.order,
            })
        };
        let mut groups = vec![link("All", "", self.order)];
        if self.studio {
            for (label, key) in [
                ("Tableware", "tableware"),
                ("Home décor", "decor"),
                ("Linens", "linens"),
            ] {
                groups.push(link(label, key, self.order));
            }
        }
        groups.push(link("In stock", "available", self.order));
        let sorts = [
            ("Featured", ""),
            ("Newest", "new"),
            ("Price: low to high", "low"),
            ("Price: high to low", "high"),
        ];
        let q = self.query(self.group, self.order);
        json!({"page":self.page,"query":self.term,"group":self.group,"saved":self.saved,
            "filtered":!q.is_empty()||self.page>1,"suffix":self.suffix(),
            "paging":if q.is_empty(){String::from("?")}else{format!("?{q}&")},
            "groups":groups,"sorts":sorts.map(|(label,key)|link(label,self.group,key)),
            "sort_name":sorts.iter().find(|(_,key)|*key==self.order).map(|(name,_)|name),
            "sorted":!self.order.is_empty(),"count":products.len(),"products":products})
    }
}
