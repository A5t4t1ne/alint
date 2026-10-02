# Test fixture for alint, not ansible-core: a minimal stand-in module
# whose DOCUMENTATION declares only the options alint's tests rely on.

DOCUMENTATION = r'''
module: add_host
options:
  name:
    type: str
    required: true
  groups:
    type: list
'''


def main():
    pass
