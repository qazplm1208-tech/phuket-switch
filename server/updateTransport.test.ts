import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { access, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { test, type TestContext } from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { gzipSync } from 'node:zlib';

const { createUpdateFeed, trustedUpdateUrl } = await import(new URL('../electron/updateFeed.mjs', import.meta.url).href);
const { SwitchUpdater } = await import(new URL('../electron/updateInstaller.mjs', import.meta.url).href);
const { createUpdater } = await import(new URL('../electron/updater.mjs', import.meta.url).href);
const options = { owner: 'example', repo: 'phuket-switch', currentVersion: '1.0.0' };
const downloads = 'https://github.com/example/phuket-switch/releases';
const api = 'https://api.github.com/repos/example/phuket-switch/releases';
const name = 'Phuket.Switch.Setup.1.0.1.exe';
const version = '1.0.1';
const latest = downloads + '/latest/download/latest.yml';
const source = downloads + '/download/v' + version + '/' + name;
const content = Buffer.from('mock-upgrade-0123456789');
const checksum = (bytes: Buffer) => createHash('sha512').update(bytes).digest('base64');
const file = { url:name, size:content.length, sha512:checksum(content) };
const info = { version, path:name, sha512:file.sha512, files:[file] };
const metadata = { tag_name:'v1.0.1', assets:[{ name, id:17 }, { name:'latest.yml', id:18 }] };
type Network = (url: string, init: RequestInit & { headers: Record<string,string>; signal: AbortSignal }) => Response | Promise<Response>;
function feed(fetch: Network, extra = {}) {
  return createUpdateFeed({ ...options, net: { fetch }, ...extra });
}

// 使用真正的 NSIS 下载/就绪/缓存链路，只替换网络和临时目录，不运行安装程序。
async function environment(t: TestContext) {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'switch-update-test-'));
  t.after(()=>rm(dir,{recursive:true,force:true,maxRetries:5}));
  const appUpdateConfigPath = path.join(dir, 'app-update.yml');
  await writeFile(appUpdateConfigPath, 'updaterCacheDirName: cache\n');
  const cache = path.join(dir, 'cache');
  const pending = path.join(cache,'pending');
  const partial = path.join(cache,'phuket-resume',Buffer.from(file.sha512,'base64').toString('hex')+'.part');
  async function make(fetch: Network, config={}) {
    const native = new SwitchUpdater(feed(fetch,config), { appUpdateConfigPath, baseCachePath:dir, userDataPath:dir, version:options.currentVersion,
      isPackaged:true, whenReady:async()=>{}, onQuit:()=>assert.fail('不应注册自动安装') });
    native.logger=null;
    native.autoDownload=native.autoInstallOnAppQuit=false;
    const result=await native.checkForUpdates();
    assert.ok(result.isUpdateAvailable);
    return native;
  }
  const seed = async (data: Buffer) => {
    await mkdir(path.dirname(partial), {recursive:true});
    await writeFile(partial,data);
  };
  return { make, pending, partial, cache, seed };
}

function controller(t: TestContext, nativeUpdater: InstanceType<typeof SwitchUpdater>) {
  const previous = process.env.PORTABLE_EXECUTABLE_DIR;
  delete process.env.PORTABLE_EXECUTABLE_DIR;
  t.after(() => { if (previous !== undefined) process.env.PORTABLE_EXECUTABLE_DIR = previous; });
  const updater = createUpdater({ ...options, nativeUpdater, platform: 'win32', arch: 'x64',
    app: { isPackaged: true, quit: () => assert.fail('不应退出') },
    net: { fetch: () => assert.fail('只能访问模拟更新源') }, notify() {},
    prepareQuit: () => assert.fail('坏包不能进入退出流程'), showInstallError: () => assert.fail('不应开始安装') });
  updater.syncPreferences({ autoSilentUpdate: false });
  return updater;
}

const sliced = (start: number,end=content.length,bytes=content) =>
  new Response(bytes.subarray(start,end),{ status:206, headers:{'Content-Range':'bytes '+start+'-'+(end-1)+'/'+bytes.length} });

test('更新专用会话仅允许项目发布页、API 及 GitHub 资源重定向，不带用户凭据', async()=>{
  const allowed = (url:string)=>trustedUpdateUrl(url,options.owner,options.repo);
  for (const raw of [source,latest,api+'/assets/17','https://release-assets.githubusercontent.com/github-production-release-asset/1/test?tmp=test']) assert.ok(allowed(raw));
  for (const raw of [source.replace('https:','http:'),source.replace('github.com','github.com.example.org'),source.replace('example','other'),
    source.replace('github.com','alice@github.com'),source.replace('github.com','github.com:444'),'file:///tmp/1','https://example.invalid/path']) assert.ok(!allowed(raw));
  const calls:string[]=[];
  const net=feed((url,init)=>{
    calls.push(url);
    assert.equal(init.credentials,'omit');
    assert.equal(init.cache,'no-store');
    assert.ok(init.signal);
    assert.doesNotMatch(JSON.stringify(init.headers),/cookie|authorization|token|staging|api-key/i);
    assert.equal(init.headers.Accept,'application/octet-stream');
    return Response.json(info);
  });
  assert.equal((await net.windows()).version,version);
  assert.deepEqual(calls,[latest]);
});

test('正式地址失败后从公开 API 获取同一版本的清单和安装包；缓存命中不再下载', async t=>{
  const { make }=await environment(t);
  const hits:string[]=[];
  const fetch: Network=(url,init)=>{
    hits.push(url);
    if(url===latest) return new Response('暂时不可用',{status:502});
    if(url===api+'/latest') return Response.json(metadata);
    assert.equal(init.headers.Accept,'application/octet-stream');
    if(url===api+'/assets/18')return Response.json(info);
    if(url===api+'/assets/17')return new Response(content);
    throw Error('不应请求其他地址');
  };
  const native=await make(fetch);
  const [filename]=await native.downloadUpdate();
  assert.deepEqual(await readFile(filename),content);
  const again=await make(fetch);
  assert.deepEqual(await again.downloadUpdate(),[filename]);
  assert.deepEqual(hits,[latest,api+'/latest',api+'/assets/18',api+'/assets/17',latest,api+'/latest',api+'/assets/18']);
});

test('主清单仍可用但文件入口失败时，按原版本查询对应资产，不下载其他版本',async t=>{
  const { make }=await environment(t);
  const hits:string[]=[];
  const native=await make(url=>{
    hits.push(url);
    if(url===latest) return Response.json(info);
    if(url===source) throw Error('失去连接');
    if(url===api+'/tags/v1.0.1') return Response.json(metadata);
    if(url===api+'/assets/17') return new Response(content);
    throw Error();
  });
  await native.downloadUpdate();
  assert.deepEqual(hits,[latest,source,api+'/tags/v1.0.1',api+'/assets/17']);
});

test('预发布版本、外站链接、摘要错误、路径错配或体积异常时不创建下载任务', async()=>{
  for (const invalid of [
    { ...info, version:'1.0.1-beta.1' }, { ...info, path:'../bad.exe' },
    { ...info, files:[{...file,url:'https://outside.invalid/'+name}] },
    { ...info, files:[{...file,sha512:'invalid'}] }, { ...info, files:[{...file,size:2**40}] },
    { ...info, sha512:checksum(Buffer.from('different')) },
  ]) {
    await assert.rejects(feed(url=>Response.json(url===api+'/latest'?{...metadata,prerelease:true}:invalid)).windows());
  }
  await assert.rejects(feed(url=>url===latest?new Response('x'.repeat(1048577)):Response.json(url===api+'/latest'?{...metadata,tag_name:'v1.0.2'}:info)).windows());
});

test('1.x 安装清单、备用 API 和二进制入口都不接收预览版及 2.x 附件', async () => {
  const other = '2.0.0', exe = 'Phuket.Switch.Setup.2.0.0.exe';
  const wrong = { ...info, version:other, path:exe, files:[{ ...file, url:exe }] };
  for (const data of [wrong, { ...info, draft:true }, { ...info, prerelease:true }, { ...info, files:[file,file] }]) {
    const hits: string[] = [];
    const net = feed(url => {
      hits.push(url);
      return Response.json(url === latest ? data : { ...metadata, tag_name:'v2.0.0' });
    });
    await assert.rejects(net.windows(), { kind:'channel' });
    assert.deepEqual(hits, [latest, api + '/latest']);
    assert.equal(await net.manual(), null);
    await assert.rejects(net.asset(other, exe, {}), { kind:'manifest' });
    assert.equal(hits.length, 3);
  }
  for (const tag of ['v1.0.2-preview.1', 'v2.0.0-preview.2', 'v2.0.0']) {
    const hits: string[] = [];
    const net = feed(url => {
      hits.push(url);
      return Response.json({ ...metadata, tag_name:tag });
    });
    assert.equal(await net.manual(), null);
    assert.deepEqual(hits, [api + '/latest']);
  }
});

test('同一进程重查不会重复下载，删除、截断及等长损坏后可重下，坏包不触发退出', async t => {
  const { make } = await environment(t);
  let calls = 0;
  const native = await make(url => {
    if (url === latest) return Response.json(info);
    assert.equal(url, source); calls++;
    return new Response(content);
  });
  const u = controller(t, native);
  assert.equal((await u.check()).status, 'available');
  assert.equal((await u.download()).status, 'downloaded');
  const filename = native.installerPath;
  assert.equal((await u.check()).status, 'downloaded');
  assert.equal(calls, 1);
  assert.ok(!JSON.stringify(u.getState()).includes(filename));
  await rm(filename);
  assert.equal(u.getState().status, 'available');
  assert.equal(native.installerPath, null);
  assert.equal((await u.download()).status, 'downloaded');
  await writeFile(filename, content.subarray(0, 2));
  assert.equal((await u.check()).status, 'available');
  assert.equal((await u.download()).status, 'downloaded');
  await writeFile(filename, Buffer.alloc(content.length));
  assert.equal((await u.check()).status, 'available');
  assert.equal((await u.download()).status, 'downloaded');
  assert.deepEqual(await readFile(filename), content);
  assert.equal(calls, 4);
  await writeFile(filename, Buffer.alloc(content.length, 1));
  await assert.rejects(u.install(), /重新下载/);
  assert.equal(u.getState().status, 'available');
  assert.equal(native.autoInstallOnAppQuit, false);
});

test('换版时下载或签名失败保留旧包，验证成功才切换；重启仍复用新包并复查签名', async t => {
  const { make, cache } = await environment(t);
  const nextName = 'Phuket.Switch.Setup.1.0.2.exe';
  const nextBytes = Buffer.from('下一个安装包');
  const nextDigest = checksum(nextBytes);
  const next = { version:'1.0.2', path:nextName, sha512:nextDigest,
    files:[{ url:nextName, size:nextBytes.length, sha512:nextDigest }] };
  let newer = false, offline = false, rejectSignature = false, hits = 0;
  const fetch: Network = url => {
    if (url === latest) return Response.json(newer ? next : info);
    if (offline) return new Response('连接中断', { status:503 });
    hits++; return new Response(newer ? nextBytes : content);
  };
  const native = await make(fetch);
  const u = controller(t, native);
  await u.check(); await u.download();
  const old = native.installerPath;
  newer = true; offline = true;
  // 新进程里上一版不再有内存记录，也不能让缓存清理误删它。
  const restarted = await make(fetch);
  await assert.rejects(restarted.downloadUpdate());
  assert.deepEqual(await readFile(old), content);
  const candidate = await u.check();
  assert.equal(candidate.latestVersion, next.version);
  assert.equal(candidate.readyVersion, version);
  assert.equal((await u.download()).readyVersion, version);
  assert.equal(native.installerPath, old); assert.deepEqual(await readFile(old), content);
  offline = false; rejectSignature = true;
  native.verifySignature = async () => rejectSignature ? '测试拒绝' : null;
  const failed = await u.download();
  assert.equal(failed.readyVersion, version); assert.match(failed.error, /签名/);
  assert.equal(native.installerPath, old); assert.deepEqual(await readFile(old), content);
  rejectSignature = false;
  const success = await u.download();
  assert.equal(success.status, 'downloaded'); assert.equal(success.latestVersion, next.version);
  const saved = native.installerPath;
  assert.notEqual(old, saved); assert.deepEqual(await readFile(saved), nextBytes);
  assert.equal(hits, 3);
  const again = await make(fetch);
  assert.deepEqual(await again.downloadUpdate(), [saved]);
  assert.equal(hits, 3);
  const cfg = path.join(path.dirname(cache), 'app-update.yml');
  await writeFile(cfg, 'updaterCacheDirName: cache\npublisherName: Fixture Publisher\n');
  const blocked = await make(fetch);
  blocked.verifyUpdateCodeSignature = async () => '测试拒绝';
  await assert.rejects(blocked.downloadUpdate(), { code:'ERR_UPDATER_INVALID_SIGNATURE' });
  assert.equal(blocked.installerPath, null);
  assert.deepEqual(await readFile(old), content);
});

test('原生退出钩子复核安装包摘要，文件被替换时不交给安装器', async t => {
  const { make } = await environment(t);
  const native = await make(url => url === latest ? Response.json(info) : new Response(content));
  const [filename] = await native.downloadUpdate();
  const install = t.mock.fn(() => true);
  native.doInstall = install;
  await writeFile(filename, Buffer.alloc(content.length, 42));
  assert.equal(native.install(true, false), false);
  assert.equal(install.mock.callCount(), 0);
  await writeFile(filename, content);
  assert.equal(native.install(true, false), true);
  assert.equal(install.mock.callCount(), 1);
});

test('下载中断后即使应用重启也从落盘位置续传，校验后才触发就绪', async t=>{
  const {make,partial,pending}=await environment(t);
  const seen:string[]=[];
  const server=createServer((req,res)=>{
    seen.push(req.headers.range??'');
    res.setHeader('Content-Length',seen.length===1?content.length:content.length-7);
    if(seen.length===1) {
      res.write(content.subarray(0,7));
      // 传输到一半才断开；在首段真正写入后断开，不依赖机器速度。
      void (async()=>{
        for(let i=0;i<200;i++) {
          if ((await readFile(partial).catch(()=>null))?.length===7)break;
          await delay(10);
        }
        res.destroy();
      })();
    } else {
      res.writeHead(206,{'Content-Range':'bytes 7-'+(content.length-1)+'/'+content.length});
      res.end(content.subarray(7));
    }
  }).listen(0,'127.0.0.1');
  await once(server,'listening');
  t.after(()=>{server.closeAllConnections();server.close();});
  const local='http://127.0.0.1:'+(server.address() as AddressInfo).port;
  const fetcher:Network=async (url,init)=>{
    if(url===latest)return Response.json(info);
    assert.equal(url,source);
    const r=await fetch(local,init);
    return new Response(r.body,{status:r.status,headers:r.headers});
  };
  const first=await make(fetcher);
  first.on('update-downloaded',()=>assert.fail('中断的包不得就绪'));
  await assert.rejects(first.downloadUpdate());
  assert.deepEqual(await readFile(partial),content.subarray(0,7));
  await assert.rejects(access(path.join(pending,name)));
  const another=await make(fetcher);
  const progress:{resumed:boolean;transferred:number}[]=[];
  another.on('download-progress',(event:typeof progress[number])=>progress.push(event));
  const [filename]=await another.downloadUpdate();
  assert.deepEqual(await readFile(filename),content);
  assert.ok(progress[0].resumed);
  assert.equal(progress[0].transferred,7);
  assert.deepEqual(seen,['','bytes=7-'+(content.length-1)]);
  await assert.rejects(access(partial));
});

test('不支持 Range 时用完整响应覆盖断点；错误位置和 416 只允许一次重置', async t=>{
  for(const mode of ['ignored','wrong','416','hash','oversized','complete']){
    const {make,seed}=await environment(t);
    await seed(mode==='complete'?content:mode==='oversized'?Buffer.alloc(content.length+10):mode==='hash'?Buffer.from('oops'):content.subarray(0,4));
    const ranges:string[]=[];
    const native=await make((url,init)=>{
      if(url===latest)return Response.json(info);
      if(url.startsWith(api))return new Response(null,{status:404});
      assert.equal(url,source);
      ranges.push(init.headers.Range??'');
      if(!init.headers.Range||mode==='ignored') return new Response(content);
      if(mode==='416')return new Response(null,{status:416});
      return sliced(mode==='wrong'?5:4);
    });
    const [filename]=await native.downloadUpdate();
    assert.deepEqual(await readFile(filename),content);
    const ranged='bytes=4-'+(content.length-1);
    assert.deepEqual(ranges,mode==='complete'?[]:mode==='oversized'?['']:mode==='ignored'?[ranged]:[ranged,''],mode);
  }
});

test('完整包内容损坏、HTML 入口和过长响应不进入原生安装缓存',async t=>{
  for (const r of [new Response(Buffer.alloc(content.length)),new Response('<html>请登录</html>',{headers:{'content-type':'text/html'}}),
    new Response(Buffer.alloc(content.length+1))]){
    const {make,pending,partial}=await environment(t);
    const native=await make(url=>url===latest?Response.json(info):r);
    await assert.rejects(native.downloadUpdate());
    await assert.rejects(access(path.join(pending,name)));
    await assert.rejects(access(partial));
    assert.equal(native.installerPath,null);
  }
});

test('差分下载在变化块内部中断：重启只补剩余区间，本地块和旧安装包不重下',async t=>{
  const {make,cache,partial}=await environment(t);
  await mkdir(cache,{recursive:true});
  const map=(change:string)=>gzipSync(JSON.stringify({version:'2',files:[{name:'file',offset:0,sizes:[5,8,content.length-13],checksums:['same',change,'tail']}]}));
  const previous=Buffer.from(content);
  previous.fill(0,5,13);
  await writeFile(path.join(cache,'installer.exe'),previous);
  await writeFile(path.join(cache,'current.blockmap'),map('previous'));
  const next=map('new'), hits:string[]=[];
  const fetcher:Network=(url,init)=>{
    if(url===latest)return Response.json(info);
    if(url===source+'.blockmap')return new Response(next);
    assert.equal(url,source);
    hits.push(init.headers.Range??'');
    if(hits.length===1)return new Response(content.subarray(5,9),{status:206,headers:{'Content-Range':'bytes 5-12/'+file.size}});
    return sliced(9,13);
  };
  const first=await make(fetcher);
  await assert.rejects(first.downloadUpdate());
  assert.deepEqual(await readFile(partial),content.subarray(0,9));
  const second=await make(fetcher);
  const [filename]=await second.downloadUpdate();
  assert.deepEqual(await readFile(filename),content);
  assert.deepEqual(await readFile(path.join(cache,'current.blockmap')),next);
  assert.deepEqual(hits,['bytes=5-12','bytes=9-12']);
});

test('差分块表在每个入口验证，旧表回源同样受限，双坏只传一个可续传的完整包',async t=>{
  const oldVersion=options.currentVersion, oldName='Phuket.Switch.Setup.'+oldVersion+'.exe';
  const oldUrl=downloads+'/download/v'+oldVersion+'/'+oldName+'.blockmap';
  const oldAsset=api+'/assets/21', nextAsset=api+'/assets/20', nextUrl=source+'.blockmap';
  const map=(change:string,middle:number,format='2')=>gzipSync(JSON.stringify({version:format,
    files:[{name:'file',offset:0,sizes:[5,middle,content.length-13],checksums:['same',change,'tail']}]}));
  const previous=Buffer.concat([content.subarray(0,5),Buffer.alloc(9),content.subarray(13)]);
  const oldMap=map('old',9),newMap=map('new',8);
  for(const stage of ['网页','截断','长度错','结构错','格式不匹配','备用优先','旧表回源','旧表双坏','旧表错版','忽略范围','双坏','双坏续传','限流']) {
    const {make,cache,seed}=await environment(t);
    await mkdir(cache,{recursive:true});
    await writeFile(path.join(cache,'installer.exe'),previous);
    await writeFile(path.join(cache,'current.blockmap'),stage.startsWith('旧表')?newMap:oldMap);
    if(stage==='双坏续传')await seed(content.subarray(0,3));
    const maps:string[]=[],ranges:string[]=[],unexpected:string[]=[];
    const native=await make((url,init)=>{
      if(url===latest)return stage==='备用优先'?new Response(null,{status:503}):Response.json(info);
      if(url===api+'/latest'||url===api+'/tags/v'+version)return Response.json({...metadata,
        assets:[...metadata.assets,{name:name+'.blockmap',id:20}]});
      if(url===api+'/tags/v'+oldVersion)return Response.json({
        tag_name:'v'+(stage==='旧表错版'?version:oldVersion), assets:[{name:oldName+'.blockmap',id:21}],
      });
      if(url===api+'/assets/18')return Response.json(info);
      if([oldUrl,oldAsset,nextUrl,nextAsset].includes(url)){
        maps.push(url);
        if(url===oldUrl)return new Response('<html>旧表不可用</html>');
        if(url===oldAsset)return new Response(stage==='旧表双坏'?newMap:oldMap);
        if(stage==='限流')return url===nextUrl?new Response(null,{status:429,headers:{'retry-after':'90'}}):new Response('无效');
        if(stage.startsWith('双坏'))return new Response('无效');
        if(stage==='旧表回源'||url===(stage==='备用优先'?nextUrl:nextAsset))return new Response(newMap);
        if(stage==='截断')return new Response(newMap.subarray(0,9));
        if(stage==='长度错')return new Response(oldMap);
        if(stage==='结构错')return new Response(gzipSync(JSON.stringify({version:'2',files:[]})));
        if(stage==='格式不匹配')return new Response(map('new',8,'other'));
        return new Response('<html>网关提示</html>',{headers:{'Content-Type':'application/octet-stream'}});
      }
      if(url!==source&&url!==api+'/assets/17'){unexpected.push(url);return new Response(null,{status:404});}
      const range=init.headers.Range??'';
      ranges.push(range);
      if(!range||stage==='忽略范围')return new Response(content);
      return range==='bytes=5-12'?sliced(5,13):sliced(3);
    });
    if(stage==='限流'){
      await assert.rejects(native.downloadUpdate(),{retryAfterMs:90_000});
      assert.deepEqual(ranges,[]);
    }else{
      const [filename]=await native.downloadUpdate();
      assert.deepEqual(await readFile(filename),content);
      const full=['双坏','旧表双坏','旧表错版'].includes(stage);
      assert.deepEqual(ranges,[full?'':stage==='双坏续传'?'bytes=3-'+(file.size-1):'bytes=5-12'],stage);
    }
    assert.deepEqual(unexpected,[]);
    const expected:Record<string,string[]>={
      旧表回源:[oldUrl,oldAsset,nextAsset],旧表双坏:[oldUrl,oldAsset],
      旧表错版:[oldUrl],备用优先:[nextAsset,nextUrl],
    };
    assert.deepEqual(maps,expected[stage]??[nextUrl,nextAsset],stage);
  }
});

test('差分块表读取期间取消，不切换入口、不发送安装包请求',async t=>{
  const {make,cache}=await environment(t);
  await mkdir(cache,{recursive:true});
  await writeFile(path.join(cache,'installer.exe'),content);
  const hits:string[]=[];
  const native=await make(url=>{
    if(url===latest)return Response.json(info);
    hits.push(url);
    return new Response(new ReadableStream({start(c){c.enqueue(Buffer.from('未完成'));}}));
  });
  const pending=assert.rejects(native.downloadUpdate(),{kind:'cancelled'});
  for(let i=0;i<200&&!hits.length;i++)await delay(10);
  native.cancelTransfer();
  await pending;
  assert.deepEqual(hits,[downloads+'/download/v1.0.0/Phuket.Switch.Setup.1.0.0.exe.blockmap']);
  assert.equal(native.installerPath,null);
});

test('差分块表损坏时回退完整包，旧摘要的断点不会拼到新包或清理无关文件',async t=>{
  const {make,cache,partial,seed}=await environment(t);
  await seed(content.subarray(0,1));
  const dir=path.dirname(partial);
  await writeFile(path.join(dir,'keep.part'),'保留');
  await writeFile(path.join(dir,'a'.repeat(128)+'.part'),'旧包');
  await writeFile(path.join(cache,'installer.exe'),Buffer.from('旧包'));
  const native=await make((url,init)=>{
    if(url===latest)return Response.json(info);
    if(url.endsWith('.blockmap'))return new Response('无效块表');
    assert.equal(init.headers.Range,'bytes=1-'+(file.size-1));
    return sliced(1);
  });
  const [filename]=await native.downloadUpdate();
  assert.deepEqual(await readFile(filename),content);
  assert.deepEqual(await readdir(dir),['keep.part']);
});

test('持续有数据的慢下载超过空闲上限仍能完成，停滞时按已写入内容保留断点',async t=>{
  const {make,partial}=await environment(t);
  let stalled=true;
  const fetcher:Network=(url,init)=>{
    if(url===latest)return Response.json(info);
    if(url.startsWith(api))return new Response(null,{status:404});
    const start=stalled?0:3;
    return new Response(new ReadableStream({
      start(controller) {
        const abort=()=>controller.error(new Error('中断'));
        init.signal.addEventListener('abort',abort,{once:true});
        if(stalled) {controller.enqueue(content.subarray(0,3));return;}
        let pos=start;
        const timer=setInterval(()=>{
          if(init.signal.aborted){clearInterval(timer);return;}
          controller.enqueue(content.subarray(pos,pos+2));
          pos+=2;
          if(pos>=file.size){clearInterval(timer);init.signal.removeEventListener('abort',abort);controller.close();}
        },35);
      },
    }),stalled?{}:{status:206,headers:{'Content-Range':'bytes 3-'+(file.size-1)+'/'+file.size}});
  };
  const native=await make(fetcher,{idleTimeoutMs:220});
  const keep=setInterval(()=>{},1000);
  try{await assert.rejects(native.downloadUpdate(),{kind:'network',partialBytes:3});}
  finally{clearInterval(keep);}
  assert.deepEqual(await readFile(partial),content.subarray(0,3));
  stalled=false;
  const [filename]=await native.downloadUpdate();
  assert.deepEqual(await readFile(filename),content);
});

test('版本检查超时切换入口，限流遵守 Retry-After，手动版查询失败时仍可查看发布页',async t=>{
  const calls:string[]=[];
  const fx=feed(async (url,init)=>{
    calls.push(url);
    if(url===latest) {
      await new Promise<void>(resolve=>init.signal.addEventListener('abort',()=>resolve(),{once:true}));
      throw Error('已中断');
    }
    if(url===api+'/latest')return Response.json(metadata);
    return Response.json(info);
  },{checkTimeoutMs:60});
  const keep=setInterval(()=>{},1000);
  try{assert.equal((await fx.windows()).version,version);}
  finally{clearInterval(keep);}
  assert.deepEqual(calls,[latest,api+'/latest',api+'/assets/18']);
  t.mock.timers.enable({apis:['Date'],now:Date.now()});
  let checks=0;
  const limited=feed(()=>{checks++;return new Response(null,{status:429,headers:{'retry-after':'90'}});});
  await assert.rejects(limited.windows(),{retryAfterMs:90000});
  assert.equal(checks,2);
  t.mock.timers.tick(1000);
  await assert.rejects(limited.windows(),{retryAfterMs:89000});
  assert.equal(checks,2);
  const manual=feed(url=>url===api+'/latest'?new Response(null,{status:503}):Response.json(info));
  assert.equal((await manual.manual()).tag_name,'v1.0.1');
});

test('关闭静默下载时中止在途读取，不切换入口、不安装；重新下载仍能续传',async t=>{
  const {make,partial}=await environment(t);
  let calls=0;
  const native=await make((url,init)=>{
    if(url===latest)return Response.json(info);
    calls++;
    if(calls===1)return new Response(new ReadableStream({
      start(controller){controller.enqueue(content.subarray(0,6));},
    }));
    assert.equal(init.headers.Range,'bytes=6-'+(content.length-1));
    return sliced(6);
  });
  const ongoing=assert.rejects(native.downloadUpdate(),{kind:'cancelled',partialBytes:6});
  for(let i=0;i<200;i++){
    if((await readFile(partial).catch(()=>null))?.length===6)break;
    await delay(10);
  }
  native.cancelTransfer();
  await ongoing;
  assert.equal(calls,1);
  assert.equal(native.installerPath,null);
  assert.deepEqual(await readFile(partial),content.subarray(0,6));
  const [filename]=await native.downloadUpdate();
  assert.deepEqual(await readFile(filename),content);
  assert.equal(calls,2);
});

test('下载中途失去响应后优先切换 API 入口，续传前重新取得版本相符的地址',async t=>{
  const {make}=await environment(t);
  const hits:string[]=[];
  const native=await make((url,init)=>{
    hits.push(url);
    if(url===latest)return Response.json(info);
    if(url===source)return new Response(content.subarray(0,5));
    if(url===api+'/tags/v1.0.1')return Response.json(metadata);
    assert.equal(url,api+'/assets/17');
    assert.equal(init.headers.Range,'bytes=5-'+(content.length-1));
    return sliced(5);
  });
  await assert.rejects(native.downloadUpdate(),{partialBytes:5});
  const [filename]=await native.downloadUpdate();
  assert.deepEqual(await readFile(filename),content);
  assert.deepEqual(hits,[latest,source,api+'/tags/v1.0.1',api+'/assets/17']);
});

test('差分产物校验失败，最多改下一个完整包，不能把坏块当作成功结果',async t=>{
  const {make,cache}=await environment(t);
  await mkdir(cache,{recursive:true});
  const sameMap=gzipSync(JSON.stringify({version:'2',files:[{name:'file',offset:0,sizes:[file.size],checksums:['wrong']}]}));
  await writeFile(path.join(cache,'installer.exe'),Buffer.alloc(content.length));
  await writeFile(path.join(cache,'current.blockmap'),sameMap);
  let downloads=0;
  const native=await make((url,init)=>{
    if(url===latest)return Response.json(info);
    if(url===source+'.blockmap')return new Response(sameMap);
    downloads++;
    assert.equal(init.headers.Range,undefined);
    return new Response(content);
  });
  const [filename]=await native.downloadUpdate();
  assert.deepEqual(await readFile(filename),content);
  assert.equal(downloads,1);
});

test('包校验成功后仍需通过原生签名验证；签名失败不会进入就绪状态',async t=>{
  const {make,pending,cache}=await environment(t);
  const cfg=path.join(path.dirname(cache),'app-update.yml');
  await writeFile(cfg,'updaterCacheDirName: cache\npublisherName: Fixture Publisher\n');
  const native=await make(url=>url===latest?Response.json(info):new Response(content));
  let verified=false;
  native.verifyUpdateCodeSignature=async(names:string[],filename:string)=>{
    assert.deepEqual(names,['Fixture Publisher']);
    assert.deepEqual(await readFile(filename),content);
    verified=true;return '测试拒绝';
  };
  await assert.rejects(native.downloadUpdate(),{code:'ERR_UPDATER_INVALID_SIGNATURE'});
  assert.ok(verified);assert.equal(native.installerPath,null);
  await assert.rejects(access(path.join(pending,name)));
});
