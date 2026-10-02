# Test fixture for alint, not ansible-core: a minimal stand-in module
# whose DOCUMENTATION declares only the options alint's tests rely on.

DOCUMENTATION = r'''
module: copy
options:
  src:
    type: path
  dest:
    type: path
    required: true
  content:
    type: str
  mode:
    type: raw
'''


def main():
    pass
