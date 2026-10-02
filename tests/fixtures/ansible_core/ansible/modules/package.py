# Test fixture for alint, not ansible-core: a minimal stand-in module
# whose DOCUMENTATION declares only the options alint's tests rely on.

DOCUMENTATION = r'''
module: package
options:
  name:
    type: list
    required: true
  state:
    type: str
    required: true
'''


def main():
    pass
