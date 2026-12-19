// Run against a disposable Bazaar instance. No external network or merchant account.
const assert = require('node:assert/strict')
const { mkdirSync } = require('node:fs')
const { chromium } = require('playwright-core')

const [base, output = 'target/classic'] = process.argv.slice(2)
assert.match(base, /^http:\/\/127\.0\.0\.1:\d+$/)
mkdirSync(output, { recursive: true })

async function exercise(browser) {
  const page = await browser.newPage({ viewport: { width: 1008, height: 725 }, deviceScaleFactor: 2 })
  page.setDefaultTimeout(5000)
  const errors = []
  page.on('pageerror', e => errors.push(e.message))
  page.on('response', r => { if (r.status() >= 400) errors.push(r.url()) })
  await page.route('**/*', route => {
    if (new URL(route.request().url()).origin === base) return route.continue()
    errors.push(route.request().url())
    return route.abort()
  })
  const open = async path => {
    const response = await page.goto(base + '/classic' + path)
    assert.equal(response.status(), 200, path)
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth),
      path + ' horizontal overflow at ' + page.viewportSize().width)
  }
  const capture = name => page.screenshot({ path: output + '/' + name + '.png' })
  const button = name => page.getByRole('button', { name, exact: true }).click()
  await open('')
  // Decode the exact URL referenced by both the preload and the CSS.
  const art = await page.locator('head link[rel=preload][as=image]').evaluate(async link => {
    const image = new Image()
    image.src = link.href
    await image.decode()
    await new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done)))
    return [link.href, getComputedStyle(document.querySelector('.tabs')).backgroundImage,
      performance.getEntriesByName(link.href).map(e => e.initiatorType)]
  })
  assert.match(art[0], /\/classic\/art\.png\?v=[a-f0-9]{32}$/)
  assert(art[1].includes(art[0]))
  assert.deepEqual(art[2], ['link'])
  // Logical pixels in the 2x reference. A single wrapped line moves the next block.
  for (const [selector, x, y] of [
    ['.tabs', 317, 10], ['.bar', 8, 63], ['.pokemon', 8, 110], ['.search', 8, 217],
    ['.browse', 8, 327.5], ['.smile', 426, 180], ['.library', 187, 241],
    ['.saga', 403, 283], ['.feature h2', 187, 506], ['.lawn', 187, 693],
    ['.whats', 824, 121], ['.movers', 824, 392],
  ]) {
    const box = await page.locator(selector).first().boundingBox()
    assert(box && Math.abs(box.x - x) <= 2 && Math.abs(box.y - y) <= 2, selector)
  }
  await capture('home')
  const links = await page.locator('a').evaluateAll(all => [...new Set(all.map(a => a.href))])
  for (const link of links) {
    assert.equal(new URL(link).origin, base)
    const response = await page.request.get(link)
    assert.equal(response.status(), 200, link)
    if (link.includes('/classic/search')) assert.match(await response.text(), /class=result/, link)
  }
  console.log(links.length + ' distinct homepage destinations passed')
  async function checkTab(dept) {
    // A click can finish while the new document still has zero loaded stylesheets.
    await page.waitForLoadState('load')
    const selected = page.locator('.tabs [aria-current=page], .booktabs [aria-current=page]')
    assert.equal(await selected.count(), 1, dept)
    assert.equal(await selected.getAttribute('href'), '/classic/search?dept=' + dept)
    assert.equal(await selected.evaluate(el => getComputedStyle(el).backgroundColor), 'rgb(0, 102, 153)')
    assert(await selected.evaluate(el => el.scrollWidth <= el.clientWidth + 1), dept + ' tab clipped')
  }
  for (const width of [1008, 390]) {
    await page.setViewportSize({ width, height: 800 })
    await open('')
    const departments = await page.locator('.tabs a[href*="dept="]').evaluateAll(
      all => all.map(a => new URL(a.href).searchParams.get('dept')))
    assert.equal(departments.length, 11)
    for (const dept of departments) {
      await page.locator('.tabs a[href$="=' + dept + '"]').click()
      await checkTab(dept)
      if (dept === 'Electronics') {
        await page.waitForLoadState('load')
        assert.equal(await page.locator('article img').evaluateAll(
          all => all.filter(img => img.naturalWidth > 0).length), 2)
        await capture('electronics-' + width)
      }
      await page.locator('article h3 a').first().click()
      await checkTab(dept)
      await page.goBack()
      await checkTab(dept)
    }
  }
  console.log('All 11 department tabs passed on desktop and mobile, including product pages and Back')
  await page.setViewportSize({ width: 1008, height: 725 })
  await open('/item/poster')
  await button('Raise mock bid by $1')
  await page.getByText('$13.50').waitFor()
  await button('Save private rating')
  await page.getByText('Your rating: 5/5', { exact: false }).waitFor()
  await open('/cards')
  await page.getByRole('link', { name: 'Birthday' }).click()
  await page.getByText('Happy Birthday!', { exact: false }).waitFor()
  await open('/search')
  const products = await page.locator('article h3 a').evaluateAll(all => all.map(a => a.pathname))
  const catalog = require('../examples/amazon/classic/catalog.json')
  assert.deepEqual(products.sort(), catalog.map(i => '/classic/item/' + i.id).sort())
  async function images(selector, ids) {
    const paths = await page.locator(selector).evaluateAll(async imgs => {
      const paths = []
      for (const img of imgs) {
        img.scrollIntoView({block: 'center'})
        await img.decode()
        if (img.naturalWidth < 64 || img.naturalHeight < 64 || !img.offsetWidth || !img.offsetHeight)
          throw Error('Invalid product photo ' + img.src)
        paths.push(new URL(img.src).pathname)
      }
      return paths
    })
    assert.deepEqual(paths.sort(), ids.map(id => '/classic/' + id + '.jpg').sort())
  }
  await page.waitForLoadState('networkidle')
  const initial = await page.locator('article img').evaluateAll(imgs => ({
    loading: imgs.map(img => img.loading),
    loaded: imgs.filter(img => img.naturalWidth > 0).length
  }))
  assert(initial.loading.slice(0, 5).every(mode => mode === 'eager'))
  assert(initial.loading.slice(5).every(mode => mode === 'lazy'))
  assert(initial.loaded >= 5 && initial.loaded < catalog.length)
  await images('article img', catalog.map(i => i.id))
  for (const {id} of catalog) {
    await open('/item/' + id)
    assert(await page.locator('main img').evaluate(img =>
      img.fetchPriority === 'high' && img.loading !== 'lazy' &&
      document.querySelector('head link[rel=preload]').href === img.src))
    await images('main img', [id])
  }
  console.log(catalog.length + ' catalog and detail photos decoded')
  await open('')
  await page.getByLabel('Department').selectOption('Books')
  await page.getByLabel('Keywords').fill('Hearts')
  await button('Go!')
  await page.locator('article h3 a').click()
  await page.setViewportSize({ width: 809, height: 736 })
  await capture('book')
  await button('Add to my Wish List')
  await images('article img', ['hearts'])
  await page.locator('article h3 a').click()
  await button('Add to Shopping Cart')
  await page.getByLabel('Quantity').fill('2')
  await button('Update')
  await page.getByText('$28.00').first().waitFor()
  await images('td img', ['hearts'])
  await capture('cart')
  await page.getByText('Proceed to Checkout').click()
  await images('td img', ['hearts'])
  await capture('checkout')
  await button('Place mock order')
  assert.match(page.url(), /\/classic\/order\/\d+$/)
  await images('td img', ['hearts'])
  await page.getByText('View your orders').click()
  await button('Sign in as Alex (demo)')
  await page.getByText('Welcome, Alex Example.').waitFor()
  await page.locator('main a[href*="/order/"]').click()
  await page.getByText('$28.00').first().waitFor()
  for (const width of [320, 390, 768, 809, 900, 1024, 1440, 2016]) {
    await page.setViewportSize({ width, height: 844 })
    for (const path of ['', '/item/hearts', '/search?q=star+wars', '/account', '/wish']) {
      await open(path)
      if (width === 390 && path === '') await capture('mobile')
    }
  }
  await page.setViewportSize({ width: 375, height: 812 })
  await open('')
  await page.getByLabel('Keywords').fill('fleece')
  await button('Go!')
  await button('Add to Shopping Cart')
  await button('Delete')
  await page.getByText('Your Shopping Cart is empty.').waitFor()
  assert.deepEqual(errors, [])
  console.log('Desktop checkout, receipt, mobile cart and eight viewport widths passed')
}

;(async () => {
  const browser = await chromium.launch({ channel: 'chrome' })
  try { await exercise(browser) } finally { await browser.close() }
})().catch(e => { console.error(e); process.exitCode = 1 })
