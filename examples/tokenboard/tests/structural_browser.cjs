// Narrow real-LiveSocket browser qualification for the owned Tokenboard fixture.
const assert = require('node:assert/strict');
const {chromium} = require(process.env.TOKENBOARD_PLAYWRIGHT_MODULE || 'playwright');
(async () => {
  const url = new URL(process.argv[2]);
  const browser = await chromium.launch({executablePath:process.env.TOKENBOARD_CHROMIUM,headless:true,args:['--no-sandbox','--disable-dev-shm-usage']});
  const context = await browser.newContext({ignoreHTTPSErrors:true});
  const mode=process.argv[3] || 'websocket';
  if(mode==='longpoll') await context.addInitScript(()=>{window.WebSocket=undefined;});
  const page = await context.newPage();
  const errors=[];
  page.on('pageerror',error=>errors.push(error.message));
  const connected=()=>page.waitForFunction(()=>window.liveSocket?.isConnected() && window.liveSocket.main?.isConnected(),null,{timeout:30000});
  const clickWithoutBlur=async(selector)=>page.evaluate(selector=>document.querySelector(selector).click(),selector);
  const ids=()=>page.locator('#rows > li').evaluateAll(rows=>rows.map(row=>row.id));
  try {
    await page.goto(url.href);
    await connected();
    assert.equal(await page.locator('#label').textContent(),'<Rust & Phoenix>');
    const owner=await page.locator('#structure-owner').textContent();
    // Ordinary HTML bracket names are serialized by Phoenix into nested binary-keyed maps.
    const nestedLabel='nested "record" <img src=x onerror=alert(1)> & path\\part';
    await page.locator('#nested-label').fill(nestedLabel);
    await page.locator('#nested-count').fill('3');
    assert(await page.locator('#nested-form').evaluate(form=>form.checkValidity()));
    await page.locator('#nested-form button').click();
    await page.waitForFunction(label=>document.querySelector('#nested-result').textContent===label,nestedLabel);
    assert.equal(await page.locator('#nested-result-count').textContent(),'3');
    assert.equal(await page.locator('#nested-result-note').textContent(),'absent');
    assert.equal(await page.locator('#nested-result img').count(),0);
    assert.equal(await page.locator('#structure-owner').textContent(),owner,'nested decode stays on the original channel PID');
    await page.locator('#nested-label').fill(nestedLabel);
    await page.locator('#nested-count').fill('3');
    await page.locator('#nested-note').check();
    assert(await page.locator('#nested-form').evaluate(form=>form.checkValidity()));
    await page.locator('#nested-form button').click();
    await page.waitForFunction(()=>document.querySelector('#nested-result-note').textContent==='remember');
    assert.equal(await page.locator('#structure-owner').textContent(),owner);

    const svgNamespace='http://www.w3.org/2000/svg';
    assert(await page.locator('svg, svg *').evaluateAll((elements,namespace)=>elements.every(element=>element.namespaceURI===namespace),svgNamespace));
    assert.equal(await page.locator('svg > title').textContent(),'<Rust & Phoenix>');
    assert.equal(await page.locator('#svg-row-2 a').getAttribute('href'),'/structure?selected=diagram');
    await page.evaluate(()=>{window.originalSvgRow=document.querySelector('#svg-row-2');});
    await page.locator('#input-2').fill('dirty keyed row');
    await page.evaluate(()=>{window.originalRowInput=document.querySelector('#input-2');});
    await clickWithoutBlur('button[phx-click="reorder"]');
    await page.waitForFunction(()=>document.querySelector('#rows > li').id==='row-2');
    assert.deepEqual(await ids(),['row-2','row-1']);
    assert.deepEqual(await page.locator('#svg-rows > g').evaluateAll(rows=>rows.map(row=>row.id)),['svg-row-2','svg-row-1']);
    await clickWithoutBlur('button[phx-click="insert"]');
    await page.waitForFunction(()=>document.querySelectorAll('#rows > li').length===3);
    await clickWithoutBlur('button[phx-click="delete"]');
    await page.waitForFunction(()=>document.querySelectorAll('#rows > li').length===2);
    assert.deepEqual(await ids(),['row-3','row-2']);
    await page.waitForFunction(()=>document.querySelectorAll('#svg-rows > g').length===2 && !document.querySelector('#svg-row-1'));
    assert.deepEqual(await page.locator('#svg-rows > g').evaluateAll(rows=>rows.map(row=>row.id)),['svg-row-3','svg-row-2']);
    assert(await page.evaluate(()=>document.querySelector('#svg-row-2')===window.originalSvgRow));
    assert(await page.locator('svg, svg *').evaluateAll((elements,namespace)=>elements.every(element=>element.namespaceURI===namespace),svgNamespace));
    assert(await page.evaluate(()=>document.activeElement===window.originalRowInput && document.querySelector('#input-2')===window.originalRowInput));
    assert.equal(await page.locator('#input-2').inputValue(),'dirty keyed row');

    const draft='dirty <&>"\'';
    await page.locator('#draft').fill(draft);
    await clickWithoutBlur('button[phx-click="detail"]');
    await page.waitForFunction(()=>!document.querySelector('#detail'));
    assert.equal(await page.locator('#draft').inputValue(),draft);
    assert(await page.locator('#draft').evaluate(el=>el===document.activeElement));
    await clickWithoutBlur('button[phx-click="detail"]');
    await page.waitForFunction(()=>document.querySelector('#detail')?.textContent==='detail & safe');
    await page.locator('#form button').click();
    await page.waitForFunction(expected=>document.querySelector('#label').textContent==='host: '+expected,draft);
    assert.equal(await page.locator('svg > title').textContent(),'host: '+draft);
    assert.equal(await page.locator('#svg-row-2 title').textContent(),'host: '+draft+': row 2');
    assert.equal(await page.locator('#svg-row-2 text').textContent(),'host: '+draft+': row 2');
    assert.equal(await page.locator('#svg-row-2 img').count(),0);
    assert(await page.evaluate(()=>document.querySelector('#svg-row-2')===window.originalSvgRow));
    assert.equal(await page.locator('svg rect').getAttribute('x'),'3.5');
    assert.equal(await page.locator('svg > g[transform]').getAttribute('transform'),'translate(2 4)');
    await page.locator('#availability').click();
    await page.waitForFunction(()=>document.querySelector('#toggle').disabled);
    await page.locator('#availability').click();
    await page.waitForFunction(()=>!document.querySelector('#toggle').hasAttribute('disabled'));

    await page.locator('button[phx-click="patch"]').click();
    await page.waitForURL(value=>value.searchParams.get('tab')==='details');
    await page.waitForFunction(()=>document.querySelector('#route').textContent==='details');
    assert.equal(await page.locator('#structure-owner').textContent(),owner);
    assert.equal(await page.locator('#draft').inputValue(),draft);
    await page.locator('button[phx-click="navigate"]').click();
    await page.waitForURL(value=>value.pathname.endsWith('structure-next'));
    await connected();
    await page.waitForFunction(old=>document.querySelector('#structure-owner').textContent!==old,owner);
    assert.equal(await page.locator('#draft').inputValue(),'initial');

    await page.locator('#draft').fill('recover me <&>');
    const beforeReconnect=await page.locator('#structure-owner').textContent();
    await page.evaluate(()=>new Promise(resolve=>window.liveSocket.disconnect(resolve)));
    await page.evaluate(()=>window.liveSocket.connect());
    await connected();
    await page.waitForFunction(old=>document.querySelector('#structure-owner').textContent!==old,beforeReconnect);
    await page.waitForFunction(()=>document.querySelector('#draft').value==='recover me <&>');
    assert.equal(await page.locator('#label').textContent(),'<Rust & Phoenix>');

    // Real serializers carry opaque keys and values through typed route fields,
    // ordinary Phoenix navigation and the independent stock HEEx consumer.
    const key='opaque\\key';
    const identity={name:'quoted "name" <img src=x onerror=alert(1)>',path:'C:\\work\\module.beam',literal:'%5C',unicode:'λ',punctuation:'&+?#'};
    const serialized=JSON.stringify(identity);
    const destination=(pathname,tab,fragment)=>pathname+'?'+new URLSearchParams({[key]:serialized,tab})+'#'+fragment;
    const patch=destination(new URL(page.url()).pathname,'opaque','section%5Ctail?literal=%255C');
    const origin=url.origin;
    const checkOpaque=async(expected)=>{
      await page.waitForFunction(({value,destination})=>document.querySelector('#opaque-value')?.textContent===value && document.querySelector('#opaque-link')?.getAttribute('href')===destination,{value:serialized,destination:expected});
      const actual=new URL(page.url());
      assert.equal(actual.origin,origin);
      assert.equal(actual.pathname,new URL(expected,origin).pathname);
      assert.deepEqual(JSON.parse(actual.searchParams.get(key)),identity);
      assert.equal(actual.hash,new URL(expected,origin).hash);
      const href=await page.locator('#opaque-link').getAttribute('href');
      assert.equal(href,expected);
      assert.equal(await page.locator('#opaque-action').getAttribute('action'),expected);
      assert.equal(await page.locator('#opaque-fragment').textContent(),actual.hash.slice(1));
      assert.equal(await page.locator('#opaque-value img').count(),0);
      assert.deepEqual(JSON.parse(await page.locator('#opaque-value').textContent()),identity);
    };
    await page.locator('#opaque-patch input').fill(patch);
    await page.locator('#opaque-patch button').click();
    await page.waitForURL(value=>value.searchParams.get('tab')==='opaque');
    await checkOpaque(patch);
    const opaqueOwner=await page.locator('#structure-owner').textContent();
    const navigation=destination(url.pathname,'opaque-next','other%5ctail');
    await page.locator('#opaque-navigate input').fill(navigation);
    await page.locator('#opaque-navigate button').click();
    await page.waitForURL(value=>value.searchParams.get('tab')==='opaque-next');
    await connected();
    await page.waitForFunction(old=>document.querySelector('#structure-owner').textContent!==old,opaqueOwner);
    await checkOpaque(navigation);
    await page.goBack();
    await page.waitForURL(value=>value.searchParams.get('tab')==='opaque');
    await connected();await checkOpaque(patch);
    await page.goForward();
    await page.waitForURL(value=>value.searchParams.get('tab')==='opaque-next');
    await connected();await checkOpaque(navigation);
    const reconnectOwner=await page.locator('#structure-owner').textContent();
    await page.evaluate(()=>new Promise(resolve=>window.liveSocket.disconnect(resolve)));
    await page.evaluate(()=>new Promise(resolve=>{window.liveSocket.connect();resolve();}));
    await connected();
    await page.waitForFunction(old=>document.querySelector('#structure-owner').textContent!==old,reconnectOwner);
    await checkOpaque(navigation);
    const transport=await page.evaluate(()=>window.liveSocket.socket.transportName(window.liveSocket.socket.transport));
    assert.equal(transport.toLowerCase(),mode);
    assert.deepEqual(errors,[]);
    console.log('OWNER='+await page.locator('#structure-owner').textContent());
    // LP transport close aborts XHR, not its server-side channel. Explicitly
    // leave the observed final channel before asserting its finite retirement.
    const leavePosted=mode==='longpoll' ? page.waitForResponse(response=>new URL(response.url()).pathname==='/live/longpoll' && response.request().method()==='POST' && String(response.request().postData()).includes('"phx_leave"'),{timeout:5000}) : null;
    await page.evaluate(()=>{window.liveSocket.main.channel.leave(5000);});
    // Channel.leave's local ok can fire before LP's queued POST is sent. Wait
    // for the actual framework dispatch before disconnect cancels that batch.
    if(leavePosted) assert.equal((await leavePosted).status(),200);
    await page.evaluate(()=>new Promise(resolve=>window.liveSocket.disconnect(resolve)));
    console.log('OPAQUE_ROUTE_OK '+mode);
    console.log('BROWSER_OK');
  } finally {await context.close();await browser.close();}
})().catch(error=>{console.error(error);process.exitCode=1;});
