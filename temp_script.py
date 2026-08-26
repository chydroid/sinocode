import sys
filepath = r'e:\develop\cncoder\crates\cncoder-core\src\agent.rs'
with open(filepath, 'r', encoding='utf-8') as f:
    lines = f.readlines()
print(f"Read {len(lines)} lines")
# Show lines around line 8725
for i in range(8720, min(8730, len(lines))):
    print(f"{i+1}: {lines[i].rstrip()}")
