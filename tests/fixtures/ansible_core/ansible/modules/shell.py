# Test fixture for alint, not ansible-core: a minimal stand-in module
# whose DOCUMENTATION declares only the options alint's tests rely on.

DOCUMENTATION = r'''
module: shell
options:
  free_form:
    type: str
  cmd:
    type: str
  chdir:
    type: path
  creates:
    type: path
  removes:
    type: path
  executable:
    type: path
'''


def main():
    pass
