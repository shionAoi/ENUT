import test from 'node:test';
import assert from 'node:assert/strict';
import {appLog,clearLog,formatLog,logged,trackAgents} from '../src/app-log.ts';
import type {Agent} from '../src/types.ts';
const agent:Agent={id:'codex',name:'Codex',kind:'cloud',installed:true,running:null,connected:false,status:'detected',message:'ok',models:[],usage:null,quotas:[],updatedAt:null,capabilities:[]};
test('failed invoke is logged with its command but never its arguments',async()=>{
 clearLog();
 const call=logged(async()=>{throw 'Timeout';});
 await assert.rejects(call('connect_billing',{credential:'sk-secret'}),/Timeout/);
 assert.equal(appLog.length,1);
 assert.match(formatLog(),/^\d{4}-\d\d-\d\dT\S+ ERROR connect_billing failed: Timeout$/);
 assert.doesNotMatch(formatLog(),/sk-secret/);
 assert.equal(await logged(async()=>7)('scan_agents'),7);
 assert.equal(appLog.length,1);
});
test('agent changes are logged once, errors at error level',()=>{
 clearLog();
 trackAgents([agent]);trackAgents([agent]);
 trackAgents([{...agent,status:'error',message:'Native status timed out'}]);
 assert.deepEqual(appLog.map(e=>[e.level,e.message]),[['info','Codex: detected, disconnected — ok'],['error','Codex: error, disconnected — Native status timed out']]);
});
test('log keeps the newest 500 entries',async()=>{
 clearLog();
 const fail=logged(async()=>{throw new Error('x');});
 for(let i=0;i<505;i++)await fail(`c${i}`).catch(()=>{});
 assert.equal(appLog.length,500);
 assert.match(appLog[0].message,/^c5 failed: x$/);
});
