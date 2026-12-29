from pathlib import Path
import shutil, sys, re, os
out=Path(sys.argv[1])
roots={"cargo":Path(os.environ["CARGO_HOME"])/"registry/src", "pnpm":Path("node_modules/.pnpm"), "pnpm-tool":Path(".snap-tools/lib/node_modules/pnpm")}
for name,root in roots.items():
    if not root.exists(): continue
    for p in root.rglob("*"):
        if p.is_file() and re.match(r"^(licen[cs]e|copying|notice|copyright)([._-]|$)",p.name,re.I):
            dest=out/name/p.relative_to(root)
            dest.parent.mkdir(parents=True,exist_ok=True)
            shutil.copyfile(p,dest)
