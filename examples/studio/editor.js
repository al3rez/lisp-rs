"use strict";
const el = id => document.getElementById(id);
const fields = el("fields").elements;
const dollars = cents => "$" + (cents / 100).toFixed(2);
let store, selected, version, pending = false;

async function read(path) {
  const res = await fetch(path, {cache: "no-store"});
  if (!res.ok) throw new Error("Unable to load the store. Check Tailscale and refresh.");
  return res.json();
}

function productForm(item) {
  if (pending) return;
  selected = item;
  el("heading").textContent = item ? "Edit product" : "New product";
  for (const key of ["title", "sku", "description"]) fields[key].value = item?.[key] ?? "";
  fields.sku.readOnly = Boolean(item);
  fields.price.value = item ? (item.cents / 100).toFixed(2) : "";
  fields.art.value = item?.art ?? "sun";
  el("message").textContent = "";
  el("remove").hidden = !item;
  el("product").showModal();
}

function draw() {
  const items = Object.values(store.products);
  el("count").textContent = String(items.length);
  el("items").replaceChildren(...items.map(item => {
    const row = document.createElement("li");
    const copy = document.createElement("div");
    const sku = document.createElement("small");
    const price = document.createElement("span");
    const edit = document.createElement("button");
    copy.textContent = item.title;
    sku.textContent = item.sku;
    copy.append(sku);
    price.textContent = dollars(item.cents);
    edit.textContent = "Edit";
    edit.setAttribute("aria-label", "Edit " + item.title);
    edit.onclick = () => productForm(item);
    row.append(copy, price, edit);
    return row;
  }));
  el("version").textContent = "Release " + version;
  el("switch").querySelector("button").disabled = el("layout").value === store.layout;
}

async function save(path, body, status, done) {
  if (pending) return;
  pending = true;
  const controls = [...document.querySelectorAll("form:not([method]) :is(input, textarea, select, button)")];
  controls.forEach(node => node.disabled = true);
  status.textContent = "Saving…";
  try {
    const res = await fetch(path, {method: "POST", headers: {"Content-Type": "application/json"}, body: JSON.stringify(body)});
    if (res.status === 409) status.textContent = "Changes conflict. Check the SKU and catalog capacity, then refresh.";
    else if (!res.ok) status.textContent = "Could not save. Check the fields and try again.";
    else {
      done(await res.json());
      status.textContent = path === "/edit" ? "Saved." : "Published. Reload the storefront to see the change.";
    }
  } catch {
    status.textContent = "Connection lost. Refresh to check your changes.";
  } finally {
    pending = false;
    controls.forEach(node => node.disabled = false);
    draw();
  }
}

el("details").onsubmit = event => {
  event.preventDefault();
  const next = Object.fromEntries(new FormData(event.target));
  save("/edit", {kind:"details", expected:store.details, next}, el("saved"), () => { store.details = next; });
};
el("layout").onchange = draw;
el("switch").onsubmit = event => {
  event.preventDefault();
  const layout = el("layout").value;
  save("/_image/" + layout, version, el("published"), release => {
    version = release;
    store.layout = layout;
  });
};
function change(next) {
  save("/edit", {kind:"product", expected:selected, next}, el("message"), () => {
    if (next) Object.defineProperty(store.products, next.sku, {value:next, enumerable:true, configurable:true});
    else delete store.products[selected.sku];
    el("product").close();
    el("result").textContent = next ? "Product saved." : "Product deleted.";
  });
}
el("fields").onsubmit = event => {
  event.preventDefault();
  const {price, ...item} = Object.fromEntries(new FormData(event.target));
  const [whole, fraction = ""] = price.split(".");
  item.cents = Number(whole) * 100 + Number(fraction.padEnd(2,"0"));
  item.sku = item.sku.trim();
  item.title = item.title.trim();
  if (!item.sku || !item.title || !item.cents) {
    el("message").textContent = "Enter a title, SKU and a positive price.";
    return;
  }
  change(item);
};
el("add").onclick = () => productForm(null);
el("close").onclick = () => el("product").close();
el("product").oncancel = event => { if (pending) event.preventDefault(); };
el("remove").onclick = () => {
  el("detail").textContent = selected.title + " will be removed from the store.";
  el("confirm").returnValue = "no";
  el("confirm").showModal();
};
el("confirm").onclose = () => { if (el("confirm").returnValue === "yes") change(null); };
async function init() {
  version = await read("/_image");
  store = await read("/store");
  if (version !== await read("/_image")) throw new Error("Layout changed while loading. Refresh to continue.");
  for (const [key,value] of Object.entries(store.details)) el("details").elements.namedItem(key).value = value;
  el("layout").value = store.layout;
  draw();
  el("notice").hidden = true;
  el("workspace").hidden = false;
}
init().catch(error => { el("notice").textContent = error.message; });
