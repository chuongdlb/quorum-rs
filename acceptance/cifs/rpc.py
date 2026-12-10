import json,sys,urllib.request
def rpc(port,m,*p,timeout=10):
    r=urllib.request.Request(f'http://127.0.0.1:{port}',json.dumps({'jsonrpc':'2.0','id':1,'method':m,'params':list(p)}).encode(),{'Content-Type':'application/json'})
    return json.load(urllib.request.urlopen(r,timeout=timeout))
if __name__=='__main__':
    port=int(sys.argv[1]); m=sys.argv[2]; p=[json.loads(x) if x[:1] in '[{"0123456789tf' and x not in('0x',) and not x.startswith('0x') else x for x in sys.argv[3:]]
    print(json.dumps(rpc(port,m,*p)))
