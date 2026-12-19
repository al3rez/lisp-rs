// Run against a disposable, loopback-only app with an isolated browser context.
const {chromium} = require('playwright');
const {execFileSync,spawn} = require('node:child_process');
const fs = require('node:fs');
const assert = require('node:assert/strict');
const path = require('node:path');
const {once} = require('node:events');
const {createInterface} = require('node:readline');

process.chdir(path.resolve(__dirname,'..'));
const bin = path.resolve(process.env.CARGO_TARGET_DIR || 'target','release','lisp-rs');
const pack = (...args) => execFileSync('python3',['tests/fixtures/editor/pack.py', ...args]);
async function exercise(url,token,publish,native=false) {
  const browser = await chromium.launch({
    ...(process.env.CHROME_PATH && {executablePath:process.env.CHROME_PATH}),
    headless: true
  });
  try {
    const context = await browser.newContext({ignoreHTTPSErrors:native});
    const editor = await context.newPage();
    const errors = [];
    editor.on('pageerror', error => errors.push(error.message));
    editor.setDefaultTimeout(5000);
    await editor.goto(url+'/edit');
    const field = id => editor.locator('#'+id);
    const msg = text => editor.getByText(text,{exact:true}).waitFor();
    await msg('Add your first product using the form.');
    await field('title').fill('Linen <bag> & tea');
    await field('sku').fill('TEA');
    await field('price').fill('14.05');
    await field('key').fill('wrong');
    await field('save').click();
    await msg('Check the store access key and try again.');
    await field('key').fill(token);
    await field('save').click();
    await msg('Product saved.');
    await msg('Linen <bag> & tea');
    assert.equal(await editor.evaluate(()=>localStorage.length+sessionStorage.length),0);
    const page = await context.newPage();
    await page.goto(url);
    assert.match(await page.textContent('main'),/Linen <bag> & tea.*\$14\.05/);
    await editor.getByRole('button',{name:'Edit Linen <bag> & tea'}).click();
    await field('price').fill('11.25');
    publish();
    await field('save').click();
    await msg('$11.25');
    await page.reload();
    assert.equal(await page.textContent('mark'),'$11.25');
    for(const width of [390,1280]) {
      await editor.setViewportSize({width,height:850});
      assert.ok(await editor.evaluate(()=>document.documentElement.scrollWidth<=innerWidth));
      if(process.env.SCREEN_DIR) await editor.screenshot({path:path.join(process.env.SCREEN_DIR,width+'.png')});
    }
    await editor.getByRole('button',{name:'Edit Linen <bag> & tea'}).click();
    // Lose the acknowledgement after a real commit. Require a successful
    // readback before allowing a retry, even if the first refresh fails.
    await field('price').fill('11.20');
    await editor.route('**/edit',async route=>{
      assert.equal((await route.fetch()).status(),200);
      await route.fulfill({status:503,body:'commit unconfirmed'});
    },{times:1});
    await field('save').click();
    await msg('Save unconfirmed. Refresh the catalog before trying again.');
    assert.ok(await field('save').isDisabled());
    await editor.route('**/products',route=>route.fulfill({status:503}),{times:1});
    await field('refresh').click();
    await msg('Could not load the catalog. Refresh to retry.');
    assert.ok(await field('remove').isDisabled());
    await field('refresh').click();
    await msg('$11.20');
    await editor.getByRole('button',{name:'Edit Linen <bag> & tea'}).click();
    // A second merchant saves a new price while the first form is open.
    const other = await context.request.post(url+'/edit', {
      headers: {Authorization:'Bearer '+token},
      data: {
        expected: {sku:'TEA', title:'Linen <bag> & tea', cents:1120},
        next: {sku:'TEA', title:'Linen <bag> & tea', cents:1099}
      }
    });
    assert.equal(other.status(),200);
    await field('save').click();
    await msg('The catalog changed or the SKU is taken. Refresh and select the product again.');
    await field('refresh').click();
    await msg('$10.99');
    await editor.getByRole('button',{name:'Edit Linen <bag> & tea'}).click();
    await field('remove').click();
    await editor.getByRole('dialog').or(editor.getByRole('alertdialog')).getByText('Cancel').click();
    assert.equal(await field('sku').inputValue(),'TEA');
    await field('remove').click();
    await editor.getByRole('button',{name:'Delete product'}).click();
    await msg('Product deleted.');
    await msg('Add your first product using the form.');
    assert.deepEqual(errors,[]);
    console.log('Browser editor passed: authorization, add, live publish, edit, storefront, narrow and wide layouts, unconfirmed save, stale edit rejection, cancel and delete.');
  } finally { await browser.close(); }
}

async function cargo() {
  const dir = fs.mkdtempSync('/tmp/lisp-editor-');
  const file = path.join(dir,'app.lisp');
  fs.writeFileSync(file,pack());
  const app = spawn(bin,['app',file,dir],{stdio:['ignore','pipe','inherit']});
  try {
    const [url] = await Promise.race([
      once(createInterface({input: app.stdout}), 'line'),
      once(app,'exit').then(() => {throw Error('App stopped before startup');})
    ]);
    const token=fs.readFileSync(path.join(dir,'write.token'),'utf8');
    await exercise(url,token,()=>execFileSync(bin,['publish',dir,'1','-'],{input:pack('--feature')}));
  } finally {
    if(app.exitCode===null && app.signalCode===null) {
      const stopped=once(app,'exit');
      app.kill('SIGTERM');
      await stopped;
    }
    fs.rmSync(dir,{recursive:true,force:true});
  }
}

// Keep the Docker network disabled. Forward only this test browser's
// loopback TLS connections into the disposable container.
async function native(id) {
  assert.match(id,/^[a-f0-9]{64}$/);
  const exec=(...args)=>execFileSync('docker',['exec',id,...args],{encoding:'utf8'});
  const dir='/pressure/image';
  const token=exec('cat',dir+'/write.token');
  const sessions=new Map();
  const relay=require('node:net').createServer(socket=>{
    const peer=spawn('docker',['exec','-i',id,'bash','-ec',
      'exec 3<>/dev/tcp/127.0.0.1/8443; cat <&3 & reader=$!; cat >&3; kill "$reader" 2>/dev/null || true']);
    sessions.set(peer,socket);
    peer.on('close',()=>{
      sessions.delete(peer);
      socket.destroy();
    });
    socket.on('error',()=>socket.destroy());
    socket.on('close',()=>peer.stdin.end());
    peer.stdin.on('error',()=>socket.destroy());
    socket.pipe(peer.stdin);
    peer.stdout.pipe(socket);
  });
  relay.listen(0,'127.0.0.1');
  await once(relay,'listening');
  try {
    await exercise('https://localhost:'+relay.address().port,token,()=>{
      const reply=exec('sh','-ec','/worker send '+dir+'/owner.sock </publish.json');
      assert.deepEqual(JSON.parse(reply),['reloaded',2]);
    },true);
  } finally {
    relay.close();
    for (const [peer,socket] of sessions) {
      socket.destroy();
      peer.kill('SIGKILL');
    }
  }
}

(process.argv[2]==='--native'?native(process.argv[3]):cargo())
  .catch(err=>{console.error(err);process.exitCode=1;});
