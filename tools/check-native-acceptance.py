"""Exercita a janela, o editor e o cofre nativo no binário de teste da v2."""

import json
import os
import subprocess
import sys
from pathlib import Path
from uuid import uuid4


def main():
    binary = Path(sys.argv[1]).resolve(strict=True)
    sql = "SELECT 42"
    steps = [
        {"set_sql": sql},
        {"expect_sql": sql},
        {"test_credentials": uuid4().hex},
        {"close": True},
    ]
    env = dict(os.environ, MYGUI_SCRIPT=json.dumps(steps))
    result = subprocess.run(
        [binary, "--new-instance", "--dsn-stdin"],
        input="mysql://fixture:@127.0.0.1:9/?ssl=false\n",
        env=env,
        capture_output=True,
        text=True,
        timeout=90,
    )
    print(result.stdout, end="")
    print(result.stderr, end="", file=sys.stderr)
    if result.returncode or not {"cofre-ok", "pronto"} <= set(result.stdout.splitlines()):
        raise SystemExit("Falha no teste nativo de janela, editor ou cofre.")


if __name__ == "__main__":
    main()
