// Drive a running Bazaar instance in Chrome: seed a demo store, buy from it
// as a shopper through the (mock or Stripe test) hosted checkout, fulfil the
// order, and capture screenshots. Fails on console errors, CSP violations or
// horizontal overflow on a phone-width viewport.
//
//   NODE_PATH=/path/to/node_modules BAZAAR_EMAIL=… BAZAAR_PASSWORD=… \
//     node scripts/bazaar-browser.cjs https://host:port OUT_DIR
const {chromium} = require('playwright-core');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const [base, out = 'bazaar-shots'] = process.argv.slice(2);
const email = process.env.BAZAAR_EMAIL;
const password = process.env.BAZAAR_PASSWORD;
assert(base && email && password, 'usage: BAZAAR_EMAIL=… BAZAAR_PASSWORD=… node bazaar-browser.cjs BASE [OUT]');
fs.mkdirSync(out, {recursive: true});

const store = {name: 'Fieldwork Ceramics', slug: 'fieldwork', headline: 'Wheel-thrown stoneware, fired in small batches.'};
const products = [
  {title: 'Speckled Mug', art: 'wave', description: 'A heavy, speckled stoneware mug with a satin glaze.\nDishwasher safe.',
   variants: [['Small · 8 oz', '18', '12'], ['Large · 12 oz', '24', '8']]},
  {title: 'Bud Vase', art: 'bloom', description: 'A narrow-necked vase for a single stem.', variants: [['', '32', '5']]},
  {title: 'Serving Bowl', art: 'sun', description: 'A wide bowl for salads and bread.', variants: [['', '64', '3']]},
  {title: 'Linen Napkins', art: 'stripe', description: 'Set of four stonewashed linen napkins.', variants: [['', '28', '']]},
  {title: 'Arch Planter', art: 'arch', description: 'Planter with drainage hole and saucer.', variants: [['', '46', '6']]},
  {title: 'Tile Coasters', art: 'grid', description: 'Four glazed tiles with cork backs.', variants: [['', '22', '']]},
];

const problems = [];
function watch(page, label) {
  // Expected: 401 for the first login attempt on a fresh instance and 422
  // for the deliberately declined test card. Anything else is a failure.
  page.on('console', m => {
    if (m.type() === 'error' && !/status of (401|422)/.test(m.text())) problems.push(`${label}: ${m.text()}`);
  });
  page.on('pageerror', e => problems.push(`${label}: ${e.message}`));
}
async function shot(page, name) {
  await page.screenshot({path: path.join(out, `${name}.png`), fullPage: true});
}
async function noOverflow(page, label) {
  const [sw, iw] = await page.evaluate(() => [document.scrollingElement.scrollWidth, innerWidth]);
  assert(sw <= iw, `${label} overflows horizontally (${sw} > ${iw})`);
}

(async () => {
  const pin = process.env.BAZAAR_TEST_SPKI;
  if (pin) {
    assert.match(base, /^https:\/\/localhost:\d+$/);
    assert.match(pin, /^[a-zA-Z0-9+/]{43}=$/);
  }
  const args = pin ? ['--ignore-certificate-errors-spki-list=' + pin] : [];
  const browser = await chromium.launch({channel: 'chrome', headless: true, args});
  try {
    // ---- merchant
    const mctx = await browser.newContext({viewport: {width: 1280, height: 860}});
    const m = await mctx.newPage();
    watch(m, 'merchant');
    await m.goto(`${base}/`);
    await shot(m, '01-landing');
    await m.goto(`${base}/login`);
    await m.fill('input[name=email]', email);
    await m.fill('input[name=password]', password);
    await m.click('button.primary');
    if (!m.url().endsWith('/admin')) {
      await m.goto(`${base}/signup`);
      await m.fill('input[name=name]', store.name);
      await m.fill('input[name=slug]', store.slug);
      await m.fill('input[name=email]', email);
      await m.fill('input[name=password]', password);
      await m.click('button.primary');
      await m.waitForURL(`${base}/admin`);
    }
    await m.goto(`${base}/admin/products`);
    const existing = await m.locator('table a').allTextContents();
    for (const p of products.filter(p => !existing.includes(p.title)).reverse()) {
      await m.goto(`${base}/admin/products/new`);
      await m.fill('input[name=title]', p.title);
      await m.fill('textarea[name=description]', p.description);
      await m.check(`input[name=art][value=${p.art}]`);
      const rows = m.locator('table.variants tbody tr');
      for (const [i, [name, price, stock]] of p.variants.entries()) {
        await rows.nth(i).locator('input[name=vname]').fill(name);
        await rows.nth(i).locator('input[name=vprice]').fill(price);
        await rows.nth(i).locator('input[name=vstock]').fill(stock);
      }
      if (p.title === 'Speckled Mug') await shot(m, '03-admin-product-form');
      await m.click('button.primary');
      await m.waitForURL(/\/admin\/products\?m=created/);
    }
    await m.goto(`${base}/admin/settings`);
    await m.fill('input[name=headline]', store.headline);
    await m.check('input[name=theme][value=market]');
    await m.check('input[name=accent][value=clay]');
    await m.click('button.primary');
    await m.waitForURL(/m=saved/);

    // Only exercise publishing against a fresh, isolated local fixture.
    if (process.env.BAZAAR_TEST_DESIGN === '1') {
      assert.equal(new URL(base).hostname, pin ? 'localhost' : '127.0.0.1');
      const visitor = await browser.newPage();
      watch(visitor, 'design-visitor');
      await m.click('nav a[href="/admin/design"]');
      const name = m.getByLabel('Store name', {exact:true});
      const headline = m.getByLabel('Headline', {exact:true});
      assert.equal(await name.inputValue(), store.name);
      await m.click('a:has-text("Preview a summer sale")');
      assert.match(await m.textContent('.announcement'), /Summer sale/);
      assert.match(await m.textContent('.workbench'), /15% off/);
      await name.fill('Fieldwork Studio');
      await headline.fill('Porcelain & stoneware');
      await m.selectOption('select[name=theme]', 'atelier');
      await m.selectOption('select[name=accent]', 'moss');
      await m.fill('textarea[name=source]', `(defcomponent banner (headline)
  (element p (element strong "Summer sale") " · 15% off orders over $100"))
(defcomponent caption (title price available)
  (if available (element small "Ready to ship") nil))
(defcollection featured (title price available) (and available (<= price 2000)))
(defpromotion summer-sale
  (when (>= subtotal 10000) (discount 15) (free-shipping)))`);
      await m.fill('input[name=sample]','100');
      await m.click('button:has-text("Test changes")');
      assert.match(await m.textContent('main'), /Featured/);
      assert.match(await m.textContent('.announcement'), /Summer sale/);
      assert.match(await m.textContent('.workbench'), /15% off/);
      await visitor.goto(base + '/s/fieldwork');
      assert.doesNotMatch(await visitor.textContent('body'), /Summer sale/);
      await m.setViewportSize({width:390,height:844});
      await noOverflow(m,'phone editor');
      await shot(m,'12-design-phone');
      await m.setViewportSize({width:1280,height:860});
      await shot(m,'13-design-desktop');
      await m.click('button:has-text("Publish")');
      await m.waitForURL(/m=published/);
      await visitor.reload();
      assert.match(await visitor.textContent('.announcement'), /Summer sale/);
      assert.equal(await visitor.textContent('.brand'),'Fieldwork Studio');
      assert.equal(await visitor.locator('.rows').first().locator('a').count(),1);
      await m.click('summary:has-text("Version history")');
      await m.click('a:has-text("Load v0")');
      assert.equal(await headline.inputValue(),store.headline);
      await m.click('button:has-text("Publish")');
      await m.waitForURL(/m=published/);
      await visitor.reload();
      assert.equal(await visitor.textContent('.brand'),store.name);
      assert.doesNotMatch(await visitor.textContent('body'), /Summer sale/);
      await visitor.close();
    }

    // Test discovery, filtering and private saved items across page loads.
    if (process.env.BAZAAR_TEST_DESIGN === '1') {
      const guest = await browser.newPage({viewport:{width:390,height:844}});
      watch(guest, 'catalog');
      await guest.goto(base);
      await shot(guest, '14-directory-phone');
      await guest.click('.spotlight a');
      assert.equal(await guest.locator('img.scene').evaluate(img => img.naturalWidth > 0), true);
      assert(await guest.locator('img.scene').evaluate(img =>
        img.fetchPriority === 'high' && document.querySelector('head link[rel=preload]').href === img.src));
      assert.equal(await guest.locator('img.photo[loading=lazy]').count(), 6);
      await guest.locator('img.photo').evaluateAll(async photos => {
        for (const photo of photos) {
          photo.scrollIntoView();
          await photo.decode();
        }
      });
      const search = guest.getByRole('searchbox');
      await search.fill('MUG');
      await search.press('Enter');
      await guest.waitForURL(/q=MUG/);
      assert.equal(await guest.locator('a.card').count(), 1);
      assert.equal(await guest.locator('head link[rel=preload]').count(), 0);
      await guest.click('button[aria-label="Save Speckled Mug"]');
      await guest.waitForSelector('button[aria-pressed=true]');
      assert.equal(await search.inputValue(), 'MUG');
      await guest.click('a[aria-label="Saved items"]');
      await guest.waitForURL(/view=saved/);
      assert.equal(await guest.locator('a.card').count(), 1);
      await guest.reload();
      assert.match(await guest.textContent('a.card'),/Speckled Mug/);
      const second=await browser.newPage();
      await second.goto(guest.url());
      assert.equal(await second.locator('a.card').count(), 0);
      await second.close();
      await guest.click('a.card');
      await guest.click('button[aria-label="Unsave Speckled Mug"]');
      await guest.waitForSelector('button[aria-pressed=false]');
      await guest.click('.brand');
      await guest.click('a:has-text("Tableware")');
      await guest.waitForURL(/category=tableware/);
      assert.equal(await guest.locator('a.card').count(), 3);
      await guest.click('.sort summary');
      await guest.click('a:has-text("Price: high to low")');
      await guest.waitForURL(/sort=high/);
      assert.deepEqual(await guest.locator('.meta h2').allTextContents(),['Serving Bowl','Tile Coasters','Speckled Mug']);
      await noOverflow(guest, 'sorted');
      await search.fill('nothing <b>here</b>');
      await search.press('Enter');
      await guest.waitForSelector('.empty');
      assert.equal(await guest.locator('.toolbar b').count(),0);
      await guest.close();
    }

    // ---- shopper, desktop then phone
    for (const [label, viewport] of [['desktop', {width: 1280, height: 860}], ['phone', {width: 390, height: 844}]]) {
      const sctx = await browser.newContext({viewport, isMobile: label === 'phone', hasTouch: label === 'phone'});
      const s = await sctx.newPage();
      watch(s, `shopper-${label}`);
      await s.goto(`${base}/s/${store.slug}`);
      await noOverflow(s, `${label} store`);
      await shot(s, `04-store-${label}`);
      await s.click('a.card:has-text("Speckled Mug")');
      const large = await s.locator('select[name=variant] option', {hasText: 'Large'}).getAttribute('value');
      await s.selectOption('select[name=variant]', large);
      await s.fill('input[name=quantity]', '2');
      await noOverflow(s, `${label} product`);
      await shot(s, `05-product-${label}`);
      await s.click('button:has-text("Add to cart")');
      await s.waitForURL(/\/cart\?m=added/);
      await s.goto(`${base}/s/${store.slug}/p/bud-vase`);
      await s.click('button:has-text("Add to cart")');
      await s.waitForURL(/\/cart\?m=added/);
      assert.match(await s.textContent('.totals'), /\$80\.00/);
      await noOverflow(s, `${label} cart`);
      await shot(s, `06-cart-${label}`);
      for (const total of await s.locator('td.num').all()) {
        assert(await total.evaluate(el => el.scrollWidth <= el.clientWidth), 'price clipped');
      }
      assert.match(await s.locator('input[name=review]').inputValue(), /^[a-f0-9]{64}$/);
      await s.click('button:has-text("Check out")');
      await s.waitForURL(/\/mock-stripe\/pay\/|checkout\.stripe\.com/);
      if (s.url().includes('/mock-stripe/pay/')) {
        assert.match(await s.textContent('.flash'), /Test checkout/);
        await s.fill('input[name=email]', `${label}.buyer@example.com`);
        await s.fill('input[name=name]', label === 'phone' ? 'Grace Hopper' : 'Ada Lovelace');
        await s.fill('input[name=line1]', '12 Market Street');
        await s.fill('input[name=city]', 'Portland');
        await s.fill('input[name=postal]', '97205');
        await s.fill('input[name=card]', '4000 0000 0000 0002');
        await s.click('button.primary');
        assert.match(await s.textContent('.error'), /declined/);
        await s.fill('input[name=card]', '4242 4242 4242 4242');
        await noOverflow(s, `${label} checkout`);
        await shot(s, `07-checkout-${label}`);
        await s.click('button.primary');
      }
      await s.waitForURL(/\/order\//);
      await s.waitForSelector('.ok', {timeout: 15000});
      assert.match(await s.textContent('.ok'), /Payment received/);
      await shot(s, `08-order-${label}`);
      await sctx.close();
    }

    // ---- merchant fulfils
    await m.goto(`${base}/admin/orders`);
    await shot(m, '09-admin-orders');
    await m.click('table a >> nth=0');
    await m.fill('input[name=tracking]', '1Z 999 AA1 0123456784');
    await m.click('button:has-text("Mark as shipped")');
    await m.waitForURL(/m=shipped/);
    await shot(m, '10-admin-order');
    await m.goto(`${base}/admin`);
    await shot(m, '02-admin-home');
    const phone = await browser.newContext({viewport: {width: 390, height: 844}, isMobile: true});
    const mp = await phone.newPage();
    await mp.context().addCookies(await mctx.cookies());
    await mp.goto(`${base}/admin`);
    await noOverflow(mp, 'phone admin');
    await shot(mp, '11-admin-phone');
    if (pin && process.env.BAZAAR_TEST_DESIGN === '1') {
      const session = (await mctx.cookies()).find(c => c.name === '__Host-bz_session');
      assert(session && session.httpOnly && session.secure && session.sameSite === 'Lax');
      await m.goto(base + '/admin/orders');
      await m.click('table a >> nth=0');
      await m.check('input[name=confirm]');
      await m.click('button.danger');
      await m.waitForURL(/m=refunded/);
      await m.click('form[action="/logout"] button');
      await m.waitForURL(base + '/login');
      await m.goto(base + '/admin');
      assert.equal(m.url(), base + '/login');
    }
    assert.deepEqual(problems, [], problems.join('\n'));
    console.log(`ok ${base} screenshots in ${out}`);
  } finally {
    await browser.close();
  }
})().catch(e => { console.error(e); process.exit(1); });
