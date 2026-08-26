import sys

filepath = sys.argv[1]
with open(filepath, 'r', encoding='utf-8') as f:
    lines = f.readlines()

# Step 1: Update Goal Gate detection
for i, line in enumerate(lines):
    if 'to=functions.' in line and 'has_tool_call_markers' in ''.join(lines[max(0,i-5):i+5]):
        print(f'Found target at line {i+1}')
        # The current line ends with 'to=functions.'
        # Replace it with the new markers
        new_lines = [
            '            || content.contains("to=functions.")\n',
            '            || content.contains("<minimax:tool_call>")\n',
            '            || content.contains("</minimax:tool_call>")\n',
            '            || content.contains("<parameter name=")\n',
            '            || content.contains("<invoke name=")\n',
            '            || content.contains("<grep_search>")\n',
            '            || content.contains("<read_file>")\n',
            '            || content.contains("<search>")\n',
            '            || content.contains("<run_command>")\n',
            '            || content.contains("<edit>")\n',
            '            || content.contains("<write>");\n',
        ]
        lines[i] = new_lines[0]
        for j, new_line in enumerate(new_lines[1:], 1):
            lines.insert(i + j, new_line)
        break

# Write back
with open(filepath, 'w', encoding='utf-8') as f:
    f.writelines(lines)

print('Step 1 complete!')
