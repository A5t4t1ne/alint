# Test fixture for alint, not ansible-core: a minimal stand-in module
# whose DOCUMENTATION declares only the options alint's tests rely on.

DOCUMENTATION = r'''
module: set_fact
options:
  cacheable:
    type: bool
'''


def main():
    pass
