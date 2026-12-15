# -*- coding: utf-8 -*-
"""生成 S6 多类型测试数据 s6_types.csv.

为什么要用脚本而不是手写: 这份数据的价值就在于"脏".
字段里带逗号、双引号、LF、CRLF、TAB、公式前缀、前后空格,
手写必然出错, 脚本能保证引用规则正确并且可复现.

输出: UTF-8 with BOM + CRLF + 全字段加引号.
BOM 是必须的, 否则 Power BI Desktop 打开中文列名会变乱码.
"""

import csv
import os

COLS = [
    "id",           # Int64
    "bigint",       # Int64, 含 i64 边界
    "dbl",          # Double, 含极值与无限小数
    "dec4",         # Decimal, 4 位小数
    "money",        # Currency(固定 4 位小数)
    "flag",         # Boolean
    "dt",           # DateTime, 普通
    "dt_frac",      # DateTime, 带毫秒
    "dt_edge",      # DateTime, OLE 日序边界(1899/1900/1970/9999)
    "text_comma",   # 逗号
    "text_quote",   # 双引号
    "text_newline", # 裸 LF
    "text_crlf",    # CRLF
    "text_tab",     # TAB
    "text_mixed",   # 逗号+引号+TAB+换行
    "text_lead0",   # 前导零, 必须还是文本
    "text_num_like",# 长得像数字的文本(1.10 的尾零)
    "text_emoji",   # 表情(代理对) + 重音 + 希腊字母
    "text_formula", # CSV 注入前缀
    "text_long",    # 长文本
    "text_blank",   # 空 -> null
    "text_spaces",  # 前后空格
]

LONG_A = "长文本" * 40 + ",comma,inside," + "x" * 60
LONG_B = "tail spaces test" + "y" * 120

ROWS = [
    [
        "1", "9223372036854775807", "0.1", "1234.5678", "12345.67", "true",
        "2026-01-02 03:04:05", "2026-01-02 03:04:05.123", "1899-12-31 23:59:59",
        "北京,上海,广州", 'he said "hello"', "第一行\n第二行", "行一\r\n行二",
        "a\tb\tc", 'x,y"z\tw\nv', "000123", "1.10", "😀🎉 中文 café Ω",
        "=1+1", LONG_A, "", "  padded  ",
    ],
    [
        "2", "-9223372036854775808", "0.3333333333333333", "-99.9999", "-0.01",
        "false", "2026-01-02 00:00:00", "2026-01-01 12:34:56.000",
        "1900-01-01 00:00:00", "a,b", '"quoted" at start', "只有一行", "single",
        "tab\there", "p|q", "007", "2.50", "日本語テキスト", "=IF(1,2,3)",
        LONG_B, "", "",
    ],
    [
        "3", "9007199254740993", "-0.0000001234", "0.0001", "0.00", "true",
        "1970-01-01 08:00:00", "2038-01-19 03:14:07.999", "9999-12-31 23:59:59",
        "末尾逗号,", '""', "\n", "\r\n", "\t", ',",\t\n', "0", "0.0",
        "🏳️‍🌈 组合表情", "@SUM(1)", "a", "", " ",
    ],
    [
        "4", "0", "1e20", "1234567.8901", "999999.99", "false",
        "2000-02-29 00:00:00", "2024-12-31 23:59:59.5", "0001-01-01 00:00:00",
        ",开头", '"', "mixed 中文\n英文", "中文\r\n换行", "x\ty", "tab\tand,comma",
        "0000001", "0000.5", "Ωμέγα", "+1", "b", "n/a", "\t",
    ],
    [
        "5", "1", "1e-20", "0.0000", "-1234567.8912", "true",
        "2026-06-15 12:00:00", "2026-06-15 00:00:00.001", "1900-02-28 00:00:00",
        "带 空格 和,逗号", 'a"b"c', "尾换行\n", "尾 CRLF\r\n", "尾TAB\t",
        'q"q,q', "12345678901234567890", "9.999", "Ñoño", "-5", "c", "",
        "  中间  空格  ",
    ],
]


def main() -> None:
    path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "s6_types.csv")
    with open(path, "w", encoding="utf-8-sig", newline="") as f:
        w = csv.writer(f, quoting=csv.QUOTE_ALL, lineterminator="\r\n")
        w.writerow(COLS)
        w.writerows(ROWS)
    print(f"写出 {path}")
    print(f"列 {len(COLS)}  行 {len(ROWS)}")
    print(f"字节 {os.path.getsize(path)}")


if __name__ == "__main__":
    main()