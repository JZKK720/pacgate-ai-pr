"""百宸内部记录。只查字段和文件版本，不能签发。"""
import argparse, datetime, hashlib, json, sys
from pathlib import Path

POLICY = {'name': 'baichen-legal-docx', 'build': '1d9bd2f869f3e8d0', 'release': '1.0.0', 'base': '1.1.0', 'source_sha256': '67720ffa6f70fb301bd6d1bda108228ebad600d11eaf210ce3aad29ab7372191', 'core': '必读', 'ndr': '按需', 'dr': '按需', 'focus': '按本案已确认材料排版，外发问题表排除内部策略。仅机械组装时不外查。法律判断按实际领域独立核验，实际 DOCX 与同版 HTML 一并交律师复核。', 'rules': {'core.md': '58d92f90485b6bbe706372ac1277b29038c28133d6da2819f3d55b6efdb8e649', 'ndr.md': '723634b43acb2e1ca3631b60317db46a8e6ef9cc00c63611e2388d807f5030d5', 'topics-ndr.md': '1b4363c555ac83f835613c4c453a36a1389661ac1948489fa045fbcde006125e', 'tasks-ndr.md': '2b8de61749cc414e88d0ae29a80aac2f60b5f856feeedcab0a8a500442203d73', 'dr.md': '5ad59c0cd726b511af1948e3d23f7a79891c2a701ad85a393c129646c0872b16', 'topics-dr.md': 'fd52a2a1b354a2693a5d4c8420d931c2ec98425febbe95c58c8eac3ee81ac86b', 'tasks-dr.md': 'ef23b9746771be1da4ec9b037ccd10e909a6b6f9d264f48bd443c9f5ebcd9161'}}
CHECKS = ('事项权限','证据版本','反证限制','律师复核状态','交付检查')

def require(ok, msg):
    if not ok:
        raise ValueError(msg)

def path(x, output=False):
    p=Path(x)
    require(x and not p.is_absolute() and '..' not in p.parts and p.parts, '仅用独立的工作区相对路径')
    require(not any(q.is_symlink() for q in (p,*p.parents)), '不接受链接')
    require(p.parent.is_dir() and (not p.exists() if output else p.is_file()), '请检查输入或新回执路径')
    return p

def pairs(items):
    require(len(dict(items))==len(items),'重复字段')
    return dict(items)

def load(p):
    require(p.stat().st_size<80000,'记录过长，请按阶段分批')
    return json.loads(p.read_text(encoding='utf8'),object_pairs_hook=pairs)

def text(x):
    return type(x)==str and x.strip() not in ('','待填','略','-','通过','无','不适用','TODO')

def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('action',choices=['record','verify'])
    parser.add_argument('review')
    parser.add_argument('log')
    parser.add_argument('--project',required=True)
    parser.add_argument('--files',nargs='+',required=True)
    a=parser.parse_args()
    source=path(a.review)
    log=path(a.log,a.action=='record')
    r=load(source)
    require(set(r)==set('build project phase transaction dispute reason checks mode gaps'.split()),'复核字段不齐或多余')
    require(r['build']==POLICY['build'] and text(r['project']) and r['project']==a.project,'项目或适用版不符')
    require(text(r['phase']) and text(r['reason']),'说明阶段、适用和排除原因')
    require(r['mode'] in ('内部复核','补查','待律师决定'),'仅限内部复核')
    require(isinstance(r['checks'],dict) and set(r['checks'])==set(CHECKS) and all(text(x) for x in r['checks'].values()),'五项必须逐项说明')
    require(type(r['gaps'])==list and all(text(x) for x in r['gaps']) and (r['gaps'] or r['mode']=='内部复核'),'请说明补查或待决事项')
    selected=['core']
    for name,field in [('ndr','transaction'),('dr','dispute')]:
        value=r[field]
        require(type(value)==bool,'请据实填写领域')
        level=POLICY[name]
        require(level=='按需' or value==(level=='必读'), '领域遗漏或超出入口范围 '+name)
        if value:selected.append(name)
    hashes={}
    for f in a.files:
        p=path(f)
        require(p not in [source,log] and str(p) not in hashes and 0<p.stat().st_size<=60000000,'重复、空白或超限文件')
        with p.open('rb') as h:
            hashes[str(p)]=hashlib.file_digest(h,'sha256').hexdigest()
    value=dict(policy=POLICY,selected=selected,review=r,files=hashes,external_release=False,lawyer_approval=False)
    if a.action=='record':
        value['created']=datetime.datetime.now(datetime.timezone.utc).isoformat()
        raw=json.dumps(value,ensure_ascii=False,indent=2)
        require(len(raw.encode())<80000,'按阶段分批')
        with log.open('x',encoding='utf8') as f:f.write(raw)
    else:
        actual=load(log)
        require(bool(actual.pop('created',None)) and actual==value,'记录或稿本变化，请重新复核')
    print('已记录' if a.action=='record' else '记录与文件一致',POLICY['build'],*selected,'仅限内部，不构成批准')
if __name__=='__main__':
    try:main()
    except (KeyError,TypeError,ValueError,OSError) as exc:sys.exit('暂停呈现，核实记录与稿本。'+str(exc))
