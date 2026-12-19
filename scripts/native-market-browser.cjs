// Runs only against verify-native-market.sh's disposable TLS fixture.
const assert = require('node:assert/strict')
const { chromium } = require('playwright-core')

const base = process.argv[2]
assert.match(base, /^https:\/\/localhost:\d+$/)
async function shop(browser, width, number) {
  const page = await browser.newPage({ viewport: { width, height: 850 } })
  page.setDefaultTimeout(8000)
  const errors = []
  page.on('pageerror', e => errors.push(e.message))
  page.on('response', res => { if (res.status() >= 400) errors.push(res.status()) })
  await page.route('**/*', route => {
    if (new URL(route.request().url()).origin === base) return route.continue()
    errors.push('external request')
    return route.abort()
  })
  const check = async () => {
    await page.waitForLoadState('load')
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth))
    await page.evaluate(async () => {
      if (!Array.from(document.styleSheets).some(sheet => sheet.cssRules.length)) throw Error('Missing stylesheet')
      await Promise.all(Array.from(document.images, image => image.decode()))
    })
  }
  const click = async selector => {
    await Promise.all([page.waitForEvent('framenavigated', frame => frame === page.mainFrame()), page.locator(selector).first().click()])
    await check()
  }
  await page.goto(base + '/s/fieldwork')
  await check()
  await click('a[href="/s/fieldwork/p/speckled-mug"]')
  await click('button[name=save]')
  await page.locator('button[aria-pressed=true]').first().waitFor()
  await page.fill('input[name=quantity]', '2')
  await click('form[action$="/cart/add"] button')
  await click('form[action$="/checkout"] button')
  assert.match(page.url(), /\/mock-stripe\/pay\//)
  assert.match(await page.innerText('body'), /\$25\.50/)
  for (const [name, value] of Object.entries({ email: 'buyer@example.test', name: 'Buyer',
    line1: '1 Main', city: 'Portland', postal: '97205', card: '4000000000000002' })) {
    await page.fill('input[name=' + name + ']', value)
  }
  await click('button.primary')
  assert.match(await page.innerText('body'), /declined/)
  await page.fill('input[name=card]', '4242424242424242')
  await click('button.primary')
  assert.match(page.url(), /\/s\/fieldwork\/order\/[0-9a-f]{64}/)
  await page.reload()
  assert((await page.innerText('body')).includes('Order #' + number))
  assert.match(await page.innerText('body'), /Payment received/)
  for (const name of ['__Host-bz_cart', '__Host-bz_saved']) {
    const cookie = (await page.context().cookies()).find(c => c.name === name)
    assert(cookie && cookie.secure && cookie.httpOnly && cookie.sameSite === 'Lax')
  }
  assert.deepEqual(errors, [422])
  await page.close()
  console.log(width + 'px native TLS shop, images, save, promo, decline, payment and receipt passed')
}

;(async () => {
  const pin = process.env.BAZAAR_TEST_SPKI
  assert.match(pin, /^[A-Za-z0-9+/]{43}=$/)
  const browser = await chromium.launch({ channel: 'chrome', args: ['--ignore-certificate-errors-spki-list=' + pin] })
  try {
    await shop(browser, 1280, 1001)
    await shop(browser, 390, 1002)
  } finally { await browser.close() }
})().catch(e => { console.error(e); process.exitCode = 1 })
