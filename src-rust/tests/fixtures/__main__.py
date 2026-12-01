import runpy
import sys

if len(sys.argv) < 2:
    raise SystemExit("用法：python3 -B <夹具目录> <场景模块> [参数...]")
# 只移除分派用的模块名，让场景看到原有参数；相对路径仍以调用者的工作目录为准。
runpy.run_module(sys.argv.pop(1), run_name='__main__', alter_sys=True)
