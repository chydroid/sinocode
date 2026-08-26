import sys

filepath = sys.argv[1]
with open(filepath, 'r', encoding='utf-8') as f:
    lines = f.readlines()

# Modification 1: Update Goal Gate detection markers
# Find the line with 'content.contains("to=functions.")' and update it
goal_gate_idx = None
for i, line in enumerate(lines):
    if 'content.contains("to=functions.")' in line:
        goal_gate_idx = i
        break

if goal_gate_idx:
    print(f'Found Goal Gate at line {goal_gate_idx+1}')
    # The current line is: || content.contains("to=functions.");
    # Replace it with the new markers (without semicolon, we'll add it at the end)
    new_markers = [
        '            || content.contains("to=functions.")',
        '            || content.contains("<minimax:tool_call>")',
        '            || content.contains("</minimax:tool_call>")',
        '            || content.contains("<parameter name=")',
        '            || content.contains("<invoke name=")',
        '            || content.contains("<grep_search>")',
        '            || content.contains("<read_file>")',
        '            || content.contains("<search>")',
        '            || content.contains("<search_content>")',
        '            || content.contains("<search_file>")',
        '            || content.contains("<list_directory>")',
        '            || content.contains("<get_file_info>")',
        '            || content.contains("<read_file_lines>")',
        '            || content.contains("<multi_edit>")',
        '            || content.contains("<replace_in_file>")',
        '            || content.contains("<run_command>")',
        '            || content.contains("<edit>")',
        '            || content.contains("<write>")',
        '            || content.contains("<task>")',
        '            || content.contains("<bash>")',
        '            || content.contains("<command>");',
    ]
    
    # Replace the current line and the next line (which has the if statement)
    # Find the end of this block
    end_idx = goal_gate_idx
    for j in range(goal_gate_idx, min(goal_gate_idx + 10, len(lines))):
        if 'if has_tool_call_markers' in lines[j]:
            end_idx = j
            break
    
    print(f'Replacing lines {goal_gate_idx+1} to {end_idx+1}')
    
    # Replace lines
    new_lines = lines[:goal_gate_idx] + [m + '\n' for m in new_markers] + lines[end_idx:]
    lines = new_lines

# Write back
with open(filepath, 'w', encoding='utf-8') as f:
    f.writelines(lines)

print('Step 1 complete!')
