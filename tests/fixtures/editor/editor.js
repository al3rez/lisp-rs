"use strict";
const byId = (id) => document.getElementById(id);
let catalog = {};
let selected = null;
let busy = false;
let unconfirmed = false;

function notice(text) {
  byId("message").hidden = !text;
  byId("message").textContent = text;
}

function edit(product) {
  if (busy || unconfirmed) return;
  selected = product;
  byId("heading").textContent = product ? "Edit product" : "New product";
  byId("title").value = product?.title ?? "";
  byId("sku").value = product?.sku ?? "";
  byId("sku").readOnly = Boolean(product);
  byId("price").value = product ? (product.cents / 100).toFixed(2) : "";
  byId("cancel").hidden = byId("remove").hidden = !product;
  byId("save").textContent = product ? "Save changes" : "Add product";
  notice("");
  byId("title").focus();
}

async function refresh() {
  if (busy || byId("refresh").disabled) return;
  const loading = byId("loading");
  byId("refresh").disabled = true;
  try {
    const response = await fetch("/products", {cache: "no-store"});
    if (!response.ok) throw new Error();
    catalog = await response.json();
    const products = Object.values(catalog);
    byId("count").textContent = products.length + (products.length === 1 ? " product" : " products");
    loading.hidden = products.length > 0;
    loading.textContent = "Add your first product using the form.";
    byId("products").replaceChildren(...products.map((p) => {
      const row = document.createElement("li");
      const text = document.createElement("div");
      const title = document.createElement("strong");
      const sku = document.createElement("small");
      const price = document.createElement("span");
      const button = document.createElement("button");
      title.textContent = p.title;
      sku.textContent = p.sku;
      price.textContent = "$" + (p.cents / 100).toFixed(2);
      button.textContent = "Edit";
      button.setAttribute("aria-label", "Edit " + p.title);
      button.onclick = () => edit(p);
      text.append(title, sku);
      row.append(text, price, button);
      return row;
    }));
    if (unconfirmed) {
      unconfirmed = false;
      byId("save").disabled = byId("remove").disabled = false;
      edit(null);
      notice("Catalog refreshed. Check your change before trying again.");
    }
  } catch {
    loading.hidden = false;
    loading.textContent = "Could not load the catalog. Refresh to retry.";
  } finally {
    byId("refresh").disabled = false;
  }
}

async function change(next) {
  if (busy || unconfirmed || byId("refresh").disabled) return;
  const key = byId("key").value.trim();
  if (!key) {
    byId("key").reportValidity();
    return;
  }
  busy = true;
  const controls = byId("edit").querySelectorAll("button, input");
  controls.forEach((node) => node.disabled = true);
  byId("cancel").disabled = true;
  let saved = false;
  try {
    const response = await fetch("/edit", {
      method: "POST", headers: {"Content-Type": "application/json", Authorization: "Bearer " + key},
      body: JSON.stringify({expected: selected, next})
    });
    if (response.status === 401) notice("Check the store access key and try again.");
    else if (response.status === 409) notice("The catalog changed or the SKU is taken. Refresh and select the product again.");
    else if (response.status >= 500) unconfirmed = true;
    else if (!response.ok) notice("Could not save. Check the fields and refresh the catalog.");
    else saved = true;
  } catch {
    unconfirmed = true;
  } finally {
    controls.forEach((node) => node.disabled = false);
    byId("cancel").disabled = false;
    busy = false;
    if (unconfirmed) {
      byId("save").disabled = byId("remove").disabled = true;
      notice("Save unconfirmed. Refresh the catalog before trying again.");
    }
  }
  if (saved) {
    edit(null);
    notice(next ? "Product saved." : "Product deleted.");
    await refresh();
  }
}

byId("edit").onsubmit = (event) => {
  event.preventDefault();
  const [whole, fraction = ""] = byId("price").value.split(".");
  const sku = byId("sku").value.trim();
  const title = byId("title").value.trim();
  if (!title || !sku) return notice("Enter a name and SKU.");
  change({sku, title, cents: Number(whole) * 100 + Number(fraction.padEnd(2, "0"))});
};
byId("refresh").onclick = refresh;
byId("cancel").onclick = () => edit(null);
byId("remove").onclick = () => {
  byId("detail").textContent = selected.title + " will be removed from the storefront.";
  byId("confirm").returnValue = "no";
  byId("confirm").showModal();
};
byId("confirm").onclose = () => {
  if (byId("confirm").returnValue === "yes") change(null);
};
refresh();
