#!/usr/bin/env python3
import sys,json,os,time
sid='conversation-533';prompt=None;cancelling=False;mode=None
claude='claude-agent-acp' in sys.argv[0];pi='pi-acp' in sys.argv[0]
send=lambda v: print(json.dumps(dict(jsonrpc='2.0',**v)),flush=True)
reply=lambda id,result: send(dict(id=id,result=result))
update=lambda text: send(dict(method='session/update',params=dict(sessionId=sid,update=dict(sessionUpdate='agent_message_chunk',content=dict(type='text',text=text)))))
for line in sys.stdin:
    m=json.loads(line)
    with open('peer.log','a') as f:f.write(json.dumps(m)+'\n')
    method=m.get('method');p=m.get('params',{})
    if method in ['session/new','session/load']:
        assert not p.get('mcpServers',[])
        if not claude and not pi:
            config=json.loads(os.environ['CODEX_CONFIG'])
            assert 'mcp_servers' not in config
    if claude and method in ['session/new','session/load']:
        assert p['_meta']['claudeCode']['options']==dict(model='sonnet',effort='high')
        assert p['_meta']['systemPrompt']['append']
        mode='default'
    if method=='initialize':
        if os.environ.get('EXPECT_GATEWAY'):
            assert os.environ['ANTHROPIC_AUTH_TOKEN']=='rotated'
            assert os.environ['ANTHROPIC_BASE_URL']==os.environ['EXPECT_GATEWAY']
            assert os.environ['ANTHROPIC_MODEL']=='sonnet'
        assert p['clientCapabilities']['elicitation']==dict(form={})
        if claude:assert not os.environ.get('ANTHROPIC_API_KEY')
        else:assert not os.environ.get('CODEX_API_KEY') and not os.environ.get('OPENAI_API_KEY')
        reply(m['id'],dict(protocolVersion=1,agentCapabilities=(dict(loadSession=True) if pi else dict(loadSession=True,_meta=dict(authStatus={})))))
        if not pi:send(dict(method='_auth/status_update',params=dict(authStatus=dict(kind=('account' if os.environ.get('PEER_AUTH')=='account_then_api' else os.environ.get('PEER_AUTH','account'))))))
    elif method=='session/new':reply(m['id'],dict(sessionId=sid))
    elif method=='session/set_mode':
        assert p['sessionId']==sid and p['modeId']=='bypassPermissions';mode=p['modeId'];reply(m['id'],{})
    elif method=='session/load':
        assert p['sessionId']==sid
        while os.path.exists('hold-load') and not os.path.exists('release-load'):time.sleep(.01)
        update('APPROVED');reply(m['id'],{})
    elif method=='session/prompt':
        if pi and os.environ.get('NILES_PI_ROUTE'):
            import subprocess
            subprocess.run([os.environ['PI_ACP_PI_COMMAND']],check=True)
        elif not claude and not pi and 'model_providers' in config:
            assert os.environ[config['model_providers']['niles']['env_key']]=='secret-value'
            with open('provider.json','w') as f: json.dump(config,f)
        if claude:assert mode=='bypassPermissions'
        prompt=m['id'];text=p['prompt'][0]['text'];cancelling=False
        if os.environ.get('PEER_AUTH')=='account_then_api':
            update('AUTH_PARTIAL')
            send(dict(method='_auth/status_update',params=dict(authStatus=dict(kind='api_key'))))
        elif text=='approval':
            send(dict(id=100,method='session/request_permission',params=dict(sessionId=sid,toolCall=dict(toolCallId='tool-533',title='Owned test command'),options=[dict(optionId='yes',name='Allow once',kind='allow_once') ])))
        elif text=='request-scoped':
            send(dict(id=105,method='elicitation/create',params=dict(mode='form',requestId=prompt,message='Configure',requestedSchema=dict(type='object',properties={}))))
        elif text=='question':
            send(dict(id=103,method='elicitation/create',params=dict(mode='form',sessionId=sid,message='Choose a color',requestedSchema=dict(type='object',properties=dict(color=dict(type='string',enum=['Blue','Green'])),required=['color']))))
        elif text=='error':send(dict(id=prompt,error=dict(code=-32603,message='peer failed')))
        elif text!='hold':update(text);reply(prompt,dict(stopReason='end_turn'))
    elif method=='session/cancel':
        cancelling=True
        send(dict(id=101,method='session/request_permission',params=dict(sessionId=sid,toolCall=dict(toolCallId='late-533',title='Late approval'),options=[])))
    elif m.get('id')==101:
        assert m['result']['outcome']==dict(outcome='cancelled')
        reply(prompt,dict(stopReason='cancelled'))
    elif m.get('id')==100:
        if m['result']['outcome']==dict(outcome='cancelled'):assert cancelling
        else:
            assert m['result']['outcome']==dict(outcome='selected',optionId='yes')
            send(dict(method='session/update',params=dict(sessionId=sid,update=dict(sessionUpdate='agent_thought_chunk',content=dict(type='text',text='PRIVATE_THOUGHT')))))
            send(dict(method='session/update',params=dict(sessionId=sid,update=dict(sessionUpdate='tool_call',toolCallId='tool-533',title='Owned tool',rawInput={}))))
            update('APP');update('ROVED');reply(prompt,dict(stopReason='end_turn',usage=dict(inputTokens=7,outputTokens=4,totalTokens=11)))
            send(dict(id=102,method='session/request_permission',params=dict(sessionId=sid,toolCall=dict(toolCallId='idle-tool',title='Idle approval'),options=[])))
    elif m.get('id')==103:
        if m['result']['action']=='accept':
            assert m['result']['content']==dict(color='Blue')
            update('BLUE');reply(prompt,dict(stopReason='end_turn',usage=dict(inputTokens=2,outputTokens=1,cachedReadTokens=3,cachedWriteTokens=2,totalTokens=8)))
            send(dict(id=104,method='elicitation/create',params=dict(mode='form',sessionId=sid,message='Late',requestedSchema=dict(type='object',properties={}))))
        else:assert cancelling and m['result']['action']=='cancel'
    elif m.get('id')==104:assert m['result']['action']=='cancel'
    elif m.get('id')==102:assert m['result']['outcome']==dict(outcome='cancelled')
