import sys

filepath = sys.argv[1]
with open(filepath, 'r', encoding='utf-8') as f:
    lines = f.readlines()

# Modification 2: Add format4 parsing call in recover_text_wrapped_tool_call
# Find the DSML format section
dsml_end_idx = None
for i, line in enumerate(lines):
    if 'parse_dsml_tool_call_format' in line and 'recovered.extend' in ''.join(lines[max(0,i-5):i+5]):
        # Find the end of this block
        for j in range(i, min(i+10, len(lines))):
            if lines[j].strip() == '}' and j > i:
                # Check if next line starts with 'if recovered.is_empty()'
                if j+1 < len(lines) and 'if recovered.is_empty()' not in lines[j+1]:
                    dsml_end_idx = j
                    break
        if dsml_end_idx:
            break

if not dsml_end_idx:
    print('Could not find DSML block end!')
    # Try alternative search
    for i, line in enumerate(lines):
        if 'parse_dsml_tool_call_format' in line:
            print(f'Found DSML at line {i+1}')
            for j in range(i, min(i+15, len(lines))):
                print(f'  {j+1}: {lines[j].rstrip()}')
            break
    exit(1)

print(f'Found DSML block end at line {dsml_end_idx+1}')

# Insert new format4 parsing step after the DSML block
new_code = [
    '',
    '        // format4: MiniMax generic XML format',
    '        if recovered.is_empty() {',
    '            if let Some(recovery) = Self::parse_minimax_generic_format(&cleaned_content) {',
    '                recovered.extend(recovery.calls);',
    '                cleaned_content = recovery.cleaned_text;',
    '            }',
    '        }',
]

# Insert after dsml_end_idx
new_lines = lines[:dsml_end_idx + 1] + [c + '\n' for c in new_code] + lines[dsml_end_idx + 1:]
lines = new_lines

# Write back
with open(filepath, 'w', encoding='utf-8') as f:
    f.writelines(lines)

print('Step 2 complete!')
