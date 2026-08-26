import re

filepath = r'e:\develop\cncoder\crates\cncoder-core\src\agent.rs'

with open(filepath, 'r', encoding='utf-8') as f:
    lines = f.readlines()

# Find line 8725 (0-indexed: 8724) which is the closing brace of parse_dsml_tool_call_format
# We'll insert after line 8725 (1-indexed)
insert_line = 8725  # 1-indexed

print(f"Inserting after line {insert_line}")
print(f"Line {insert_line}: {lines[insert_line-1].rstrip()}")

# Read the new function from a separate file
with open(r'e:\develop\cncoder\new_parser_code.txt', 'r', encoding='utf-8') as f:
    new_code = f.read()

# Insert the new code
new_lines = lines[:insert_line] + ['\n'] + [new_code + '\n'] + ['\n'] + lines[insert_line:]

# Write back
with open(filepath, 'w', encoding='utf-8') as f:
    f.writelines(new_lines)

print(f"Successfully inserted new function. Total lines: {len(new_lines)}")
