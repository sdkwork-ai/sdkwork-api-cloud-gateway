// Browser-level, side-effect-free login probe. The sole POST is intercepted
// before dispatch: it intentionally omits the password, so this does not create
// a server session or test any password. Use only against the operator-owned
// console when investigating first-party login bootstrap failures.
const path = require('node:path');
const fs = require('node:fs');
const workspace = path.resolve(__dirname, '../..');
const { chromium } = require(path.join(workspace, 'sdkwork-cloudrouter/node_modules/.pnpm/playwright-core@1.61.1/node_modules/playwright-core'));
const targetPath=process.argv.find(x=>x.startsWith('--target='));
const executablePath = 'C:/Program Files/Google/Chrome/Application/chrome.exe';
const consoleOrigin = 'https://platform.aidaxuesheng.com';
const reportPath = path.resolve(__dirname, process.argv.includes('--default-scope') ? '../target/login-browser-default.json' : targetPath ? process.argv.includes('--scan-source') ? '../target/login-browser-scan.json' : '../target/login-browser-qr.json' : '../target/login-browser-before.json');
(async () => {
  const browser = await chromium.launch({ executablePath, headless: true });
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 1000 } });
    const page = await context.newPage();
    const report = { consoleOrigin, calls: [], errors: [], unexpectedWrites: [] };
    await page.route('**/*', async route => {
      const req = route.request();
      if (req.method() === 'POST' && req.url().endsWith('/app/v3/api/auth/sessions') && req.headers().origin === consoleOrigin) {
        const data = JSON.parse(req.postData() || '{}');
        report.calls.push({ method: req.method(), url: req.url(), hasAccessToken: Boolean(req.headers()['access-token']), hasAuthorization: Boolean(req.headers().authorization), hasCookie:Boolean(req.headers().cookie), bodyFields: Object.keys(data), accountType: data.accountType, loginScope: data.loginScope, sentPasswordPlaceholder:data.password === 'diagnostic-no-password', referer:req.headers().referer });
        return route.fulfill({ status: 400, contentType: 'application/problem+json', body: JSON.stringify({ code: 40004, detail: 'local diagnostic pre-credential stub' }) });
      }
      if (req.method() === 'POST' && /\/app\/v3\/api\/oauth\/device_authorizations$/.test(req.url())) return route.fulfill({ status: 503, contentType: 'application/problem+json', body: JSON.stringify({ code: 50300, detail: 'forced read-only browser diagnostic' }) });
      if (req.method() !== 'GET' && req.method() !== 'OPTIONS' && !/auth\/sessions$/.test(req.url())) report.unexpectedWrites.push({ method: req.method(), url: req.url() });
      if (req.method() === 'POST' && /\/app\/v3\/api\/auth\/sessions$/.test(req.url())) report.calls.push({ intercepted:'POST sessions', bodyKeys: Object.keys(
        (() => { try { return JSON.parse(req.postData() || '{}'); } catch { return {}; } })()
      ).filter(k => k !== 'password'), origin:req.headers().origin });
      return route.continue();
    });
    page.on('response', res => {
      const req = res.request();
      if (/\/app\/v3\/api\/system\/iam\/runtime|\/app\/v3\/api\/auth\/sessions/.test(req.url()) || res.status() >= 400) {
        report.calls.push({ method: req.method(), url: req.url(), status: res.status(), requestFields: Object.keys(req.headers()), resourceType: req.resourceType() });
      }
    });
    page.on('pageerror', err => report.errors.push(String(err).slice(0, 200)));
    const start=new URL(targetPath ? targetPath.slice(9) : '/auth/login?accountType=enterprise',consoleOrigin);
    await page.goto(start.href, { waitUntil: 'networkidle', timeout: 35000 });
    await page.waitForTimeout(1500);
    if(!targetPath) await page.getByRole('tab', { name: '账号登录', exact: true }).click().catch(() => {});
    if (!targetPath && !process.argv.includes('--default-scope')) await page.getByRole('button', { name: '企业', exact: true }).click({timeout:1000}).catch(() => {});
    await page.getByPlaceholder('用户名、手机号或邮箱').fill('manager002@aidaxuesheng.com');
    await page.getByPlaceholder('请输入密码').fill('diagnostic-no-password');
    await page.getByRole('button', { name: '登录', exact: true }).click().catch(() => {});
    await page.waitForTimeout(2700);
    report.url = page.url();
    report.title = await page.title();
    report.extractedText = (await page.locator('body').innerText()).slice(0, 1900);
    report.inputs = await page.locator('input').evaluateAll(els => els.map(e => ({ type: e.type, name: e.name, placeholder: e.placeholder, autocomplete: e.autocomplete })));
    report.buttons = (await page.locator('button,[role=tab]').allTextContents()).filter(Boolean).map(s=>s.slice(0,85)).slice(0,22);
    report.hasInjectedEntryToken = await page.evaluate(() => Boolean(globalThis.__SDKWORK_CREDENTIAL_ENTRY_BOOTSTRAP_ACCESS_TOKEN__)); fs.writeFileSync(reportPath, JSON.stringify(report, null, 2) + '\n', 'utf8');
    console.log(JSON.stringify({ buttons:report.buttons,fields:report.inputs,alerts:report.extractedText.slice(0,260) }));
  } finally { await browser.close(); }
})().catch(e => { console.error(e); process.exitCode = 1; });
